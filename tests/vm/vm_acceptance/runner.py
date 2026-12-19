from __future__ import annotations

from contextlib import contextmanager
from pathlib import Path
import app_standin
import job_trace
import argparse
import json
import os
import shutil
import subprocess
import sys
import time
import uuid
from host_pressure import dilated, dilation, timeout_report
import host_storage
from bounded_scheduler import HOST_UNAVAILABLE_STATUS

from .configuration import (
    ARTIFACTS,
    ROOT,
    failure_store_refusal,
)
from .causal_trace import (
    ActionKind,
    ActionLedger,
    ActionOutcome,
    action_boundary,
    activate_ledger,
    runner_boundary,
    vm_failure_detail,
)
from .core import (
    _ACTIVE_VM_ARTIFACT_RUN,
    LayerTermination,
    HostUnavailable,
    preflight,
)
from .failure_artifacts import (
    artifact_store,
    new_vm_artifact_directory,
    prune_vm_failure_artifacts,
    keep_run_records,
    publish_vm_failure_artifacts,
    rewritten_vm_failure,
    run_vm_artifact_janitor,
)
from .guest import Guest, observation_directory
from .overlay_placement import retire_overlay
from .staging_placement import retire as retire_staging
from .light_observer import observe_scenario_phases
from .margins import (
    MarginLedger,
    margin_document,
    margin_record_directory,
    recording_margins,
    write_margin_document,
)
from . import mode_scheduler
from .mode_scheduler import descendant_scope
from diagnostic_lifetime import TraceProducer, terminal_trace
from .provisioning import ProvisionedImageLease, ProvisionedImageSession
from .repetition import (
    MAX_REPETITIONS,
    declared_run_machine,
    execute_repetitions,
    on_declared_machine,
    repetition_record_directory,
    repetition_request,
)
from .scenario_graph import VmCaseKind, VmExecutionPlan, VmScenarioGraph
from .case_chain import VmCaseChain, VmCaseSegment
from .slot_locking import admitted_guest, admitted_vm_slot
from .guest_recipes import selected_guest_recipe
from .vm_config import (
    BUNDLE_APP_PREFIX,
    CATALOG_BUNDLE_ARTIFACT,
    VM_RUN_STANDING,
    required_repository_applications,
    measuring_performance,
    validate_vm_arguments,
)
import atomic_file
import private_directories


def retain_stress_measurements(
    work: Path, plan: VmExecutionPlan, *, root: Path = ROOT,
    status: str = "passed", error: str | None = None,
) -> Path | None:
    """Keep opt-in measurements independently of ordinary VM artifact pruning."""
    if not any(case.kind == VmCaseKind.STRESS for case in plan.cases):
        return None
    measurements = sorted(work.glob("*-performance-*.json"))
    if not measurements and status == "passed":
        raise RuntimeError("the VM stress case produced no performance measurements")

    def git(*arguments: str) -> str:
        # Run by the layer after its cases, outside any operation; git has no other end: a stall budget.
        try:
            return subprocess.run(
                ["git", *arguments], cwd=root, text=True, capture_output=True,
                check=True, timeout=dilated(10),
            ).stdout.strip()
        except subprocess.TimeoutExpired as stalled:
            raise RuntimeError(timeout_report("git " + arguments[0], 10, dilated(10))) from stalled

    source = {"commit": git("rev-parse", "HEAD"), "dirty": bool(git("status", "--porcelain"))}
    run_name = work.name.removeprefix(".").removesuffix(".active")
    destination = root / ".artifacts" / "performance" / "vm" / run_name
    private_directories.private_directory(destination, exist_ok=True)
    for measurement in measurements:
        shutil.copyfile(measurement, destination / measurement.name)
    atomic_file.write_text(destination / "report.json",
        json.dumps({
            "schema": 1, "kind": "vm-stress", "mode": plan.mode,
            "case": plan.selected_case, "source": source,
            "status": status, "error": error[:16384] if error else None,
            "measurements": [path.name for path in measurements],
        }, indent=2) + "\n", encoding="utf-8",
    )
    return destination


def retain_unsuccessful_stress_measurements(work, plan, status, error):
    # Preserve the original failure even when exporting its measurements fails.
    # The ordinary rich artifacts are still published by the caller below.
    try:
        destination = retain_stress_measurements(
            work, plan, status=status, error=str(error)
        )
        if destination is not None:
            print(f"VM stress measurements retained at {destination}")
    except Exception as export_error:
        print(f"Could not retain separate VM stress measurements: {export_error}", file=sys.stderr)


def requested_repetitions(args: argparse.Namespace):
    repetitions = getattr(args, "repeat", None)
    if repetitions is None:
        return None
    return repetition_request(
        repetitions=repetitions,
        first_index=getattr(args, "repetition_first", None) or 1,
        profile=getattr(args, "repetition_profile", None),
        profile_plan=getattr(args, "repetition_profile_plan", None),
        seed=getattr(args, "repetition_seed", None),
    )


def selected_cases(args: argparse.Namespace) -> tuple[str, ...] | None:
    """Selected cases or None for the whole mode; handles plain str from hand-built namespaces
    alongside vm_test.py's list.
    """
    value = getattr(args, "case", None)
    if value is None:
        return None
    if isinstance(value, str):
        return (value,)
    cases = tuple(value)
    return cases or None


def selection_subject(mode: str, plan: VmExecutionPlan) -> str:
    if not plan.selected_cases:
        return f"{mode} VM layer"
    if len(plan.selected_cases) == 1:
        return f"{mode} VM diagnostic case {plan.selected_cases[0]}"
    return f"{mode} VM diagnostic cases {', '.join(plan.selected_cases)}"


def repetition_subject(args, plan, repetition) -> str:
    if repetition is not None:
        return (
            f"{args.mode} VM diagnostic case {repetition.case_id} repeated "
            f"{args.repeat} times"
        )
    return selection_subject(args.mode, plan)


# Where the stand-in payload for an application no selected case declared
# lives, beside the production release directory.
FOCUSED_STANDIN_DIRECTORY = app_standin.TARGET
FOCUSED_STANDIN_BINARY = app_standin.BINARY


def stand_in_undeclared_applications(args: argparse.Namespace, plan: VmExecutionPlan) -> tuple[str, ...]:
    """Replace unused repo apps with a small stand-in to avoid copying the whole generation on each
    guest launch/restart while keeping the full catalog (launching an undeclared app fails naming
    the declaration). Keeps the declared closure, mode requirements, and apps with a background
    half; keeps all apps if any case declares none.
    """
    if plan.applications is None:
        return ()
    # Read before any case's operation opens; the catalog's answer has no other end: a stall budget.
    try:
        catalog = json.loads(subprocess.run(
            [str(dict(args.application)[CATALOG_BUNDLE_ARTIFACT]), "--seeddesk-app-catalog"],
            capture_output=True, text=True, timeout=dilated(30), check=True,
        ).stdout)
    except subprocess.TimeoutExpired as stalled:
        raise RuntimeError(timeout_report("the application catalog", 30, dilated(30))) from stalled
    kept = {
        *plan.applications,
        *required_repository_applications(args.mode),
        *(application["id"] for application in catalog["applications"] if application["background"]),
    }
    omitted = tuple(
        identifier for identifier, _path in args.application
        if identifier.startswith(BUNDLE_APP_PREFIX) and identifier != CATALOG_BUNDLE_ARTIFACT
        and identifier.removeprefix(BUNDLE_APP_PREFIX) not in kept
    )
    if not omitted:
        return ()
    standin = app_standin.ensure_standin(ROOT, Path(args.compositor).parent.parent, catalog["build_id"])
    for option in ("application", "fault_application"):
        setattr(args, option, [
            (identifier, standin if identifier in omitted else path)
            for identifier, path in getattr(args, option)
        ])
    print(
        f"VM run applications: {', '.join(sorted(kept)) or 'none'}; the other {len(omitted)} "
        "carry a stand-in payload that refuses to run.",
        flush=True,
    )
    return tuple(identifier.removeprefix(BUNDLE_APP_PREFIX) for identifier in omitted)


def staged_stand_ins(args: argparse.Namespace) -> tuple[str, ...]:
    """Return repo apps staged as the stand-in by comparing staged bytes against the stand-in
    binary, regardless of whether a focused build or guest staging placed it.
    """
    standin = Path(args.compositor).parent.parent / FOCUSED_STANDIN_DIRECTORY / FOCUSED_STANDIN_BINARY
    try:
        expected = standin.read_bytes()
    except OSError:
        return ()
    found = []
    for identifier, path in getattr(args, "application", ()):
        if not identifier.startswith(BUNDLE_APP_PREFIX) or identifier == CATALOG_BUNDLE_ARTIFACT:
            continue
        try:
            if path.stat().st_size == len(expected) and path.read_bytes() == expected:
                found.append(identifier.removeprefix(BUNDLE_APP_PREFIX))
        except OSError:
            continue
    return tuple(found)


def _focused_application_note(plan: VmExecutionPlan, stand_ins: tuple[str, ...]) -> str:
    """Explain stand-in launch refusals beside the failure report rather than leaving the
    remediation hint only in the guest session journal; empty when no stand-ins were staged.
    """
    if not stand_ins:
        return ""
    declared = (
        "" if plan.applications is None
        else f" The selected cases declared {', '.join(plan.applications) or 'no application'}."
    )
    return (
        f"\nThis runtime carried a stand-in that refuses to run in place of "
        f"{len(stand_ins)} repository application(s): {', '.join(stand_ins)}.{declared} "
        "A window that never opened may be one this case starts without declaring: "
        "add it to the case's `applications` in tests/vm/vm_acceptance/registry.py."
    )


def _run_vm_layer(
    args: argparse.Namespace,
    session: ProvisionedImageSession,
    graphs: dict[str, VmScenarioGraph],
    *,
    segment: VmCaseSegment | None = None,
) -> int:
    validate_vm_arguments(args)
    graph = graphs[args.mode]
    selection = selected_cases(args)
    plan = graph.plan(selection) if segment is None else segment.plan
    graphics_output_count = plan.graphics_output_count
    request = requested_repetitions(args)
    repetition = (
        None if request is None else graph.repetition_plan(selection[0])
    )
    # The machine whoever started this run declared it to be on. A
    # repetition declares its machines per repetition instead.
    declared_machine = declared_run_machine()
    if declared_machine is not None and repetition is not None:
        raise ValueError("a declared VM run machine cannot be combined with --repeat")
    preflight()
    stand_in_undeclared_applications(args, plan)
    ARTIFACTS.mkdir(parents=True, exist_ok=True)
    run_vm_artifact_janitor()
    host_storage.check_vm(ROOT, artifact_store())
    artifact_run = new_vm_artifact_directory(args.mode)
    work, retained = artifact_run.active, artifact_run.retained
    diagnostic_directory = observation_directory(work)
    diagnostic_margin = margin_record_directory(work) / "margins.json"
    try:
        diagnostic_producer = TraceProducer(diagnostic_directory)
    except BaseException:
        artifact_run.close()
        raise
    previous_artifact_descriptor = getattr(
        _ACTIVE_VM_ARTIFACT_RUN, "descriptor", None
    )
    _ACTIVE_VM_ARTIFACT_RUN.descriptor = artifact_run.descriptor
    lease: ProvisionedImageLease | None = None
    action_ledger = ActionLedger(progress=work / "causal-progress.jsonl")
    # Record wait margins on every layer, not only repetitions: continuous margin reveals
    # near-deadline checks in a single run, whereas failure probability needs dozens.
    margin_ledger = MarginLedger()
    margin_outcome = "incomplete"
    failure_trace_summary: str | None = None

    def write_margins() -> None:
        """Write margins outside the disposable artifact dir (which passing runs delete, yet passing
        margins are the baseline) and omit the file when no bounded wait ran so absence means
        unmeasured rather than zero margin.
        """
        if not margin_ledger.samples():
            return
        try:
            destination = write_margin_document(
                margin_record_directory(work),
                margin_document(
                    margin_ledger,
                    mode=args.mode,
                    standing=VM_RUN_STANDING,
                    selected_case=plan.selected_case,
                    planned_cases=plan.case_ids,
                    outcome=margin_outcome,
                    dilation=dilation(),
                ),
            )
            print(f"{args.mode} VM bounded-wait margins retained at {destination}")
        except Exception as error:  # pragma: no cover - evidence is best effort
            print(
                f"{args.mode} VM bounded-wait margins could not be written: {error}",
                file=sys.stderr,
            )

    def write_failure_trace(error: BaseException | None = None) -> None:
        nonlocal failure_trace_summary
        try:
            action_ledger.write_failure(work, plan, error)
            failure_trace_summary = action_ledger.compact_failure_line()
        except Exception:
            failure_trace_summary = (
                "causal trace could not be written; inspect the rich VM artifacts"
            )

    try:
        # The attempt process already did the expensive validation. Reuse is an
        # integrity and liveness check plus a private descriptor-backed name;
        # it reaches no host VM resource and therefore still precedes the slot.
        lease = session.lease(args.mode)
        # admitted_guest() coordinates with Test Worker Pool (gate VM jobs are admitted whole;
        # others request by class), Guest.vcpus sets topology, and admitted_vm_slot() owns only the
        # forwarding port range released after guest exit.
        with admitted_guest(), admitted_vm_slot() as slot, descendant_scope():
            host_storage.check_vm(ROOT, artifact_store())
            guest = Guest(
                args,
                work,
                slot,
                lease.provisioned,
                lease.key,
                lease.cache_key,
                lease,
                artifact_run.descriptor,
                graphics_output_count=graphics_output_count,
            )
            guest.planned_cases = tuple(plan.case_ids)
            guest_execution_started = time.monotonic()

            def finish_guest_timing() -> None:
                guest.transport_metrics.guest_execution_milliseconds = round(
                    (time.monotonic() - guest_execution_started) * 1000
                )

            transport_summary = "{}"
            with activate_ledger(action_ledger), recording_margins(margin_ledger):
                try:
                    with runner_boundary("guest_start"):
                        # Always a fresh guest: an unfinished layer is
                        # run again from its first case, never resumed.
                        guest.start()
                    with observe_scenario_phases(
                        args.mode,
                        diagnostic_directory,
                        planned_cases=plan.case_ids,
                    ) as case_scope:
                        with job_trace.span("VM scenarios", kind="vm"):
                            if repetition is None:
                                with on_declared_machine(guest, declared_machine):
                                    if segment is None:
                                        graph.execute(guest, plan, case_scope)
                                    else:
                                        graph.execute(guest, plan, case_scope, case_outcome=segment.observe,
                                                      case_started=segment.start)
                            else:
                                report = execute_repetitions(
                                    guest,
                                    graph,
                                    repetition,
                                    request,
                                    work=work,
                                    record_directory=repetition_record_directory(work),
                                    case_scope=case_scope,
                                )
                                if not report.complete:
                                    raise RuntimeError(
                                        f"{repetition.case_id} did not pass every "
                                        f"repetition: {report.summary_line()}"
                                    )
                    lease.assert_intact()
                    with runner_boundary("guest_stop"):
                        guest.stop()
                    finish_guest_timing()
                    transport_summary = guest.write_transport_metrics()
                    lease.assert_intact()
                except BaseException as error:
                    if isinstance(error, (KeyboardInterrupt, LayerTermination)):
                        with runner_boundary("cancellation"), action_boundary(
                            ActionKind.CANCELLATION,
                            default_outcome=ActionOutcome.CANCELLED,
                        ):
                            pass
                    action_ledger.mark_failure_boundary()
                    if not isinstance(error, (KeyboardInterrupt, LayerTermination)):
                        try:
                            finish_guest_timing()
                            guest.capture_failure()
                        except Exception:
                            pass
                    # Write the failure trace after failure evidence (which adds fixed frame
                    # identities) and after the causal boundary froze; include the failure text
                    # since the gate prints it once without storing it.
                    write_failure_trace(error)
                    try:
                        with runner_boundary("failed_guest_stop"):
                            guest.stop()
                    except Exception:
                        pass
                    raise
        measurements = retain_stress_measurements(
            work, plan,
            status="passed" if measuring_performance() else "inconclusive",
        )
        if measurements is not None:
            print(f"VM stress measurements retained at {measurements}")
        retire_overlay(work)
        retire_staging(work)
        shutil.rmtree(work)
        print(f"{args.mode} VM transport metrics: {transport_summary}")
        try:
            prune_vm_failure_artifacts(args.mode, None)
        except Exception as error:
            print(
                f"VM failure-artifact janitor skipped cleanup: {error}",
                file=sys.stderr,
            )
        if repetition is not None:
            print(
                f"{VM_RUN_STANDING} {args.mode} VM diagnostic case "
                f"{repetition.case_id} passed every repetition: "
                f"{report.summary_line()}"
            )
        else:
            print(f"{VM_RUN_STANDING} {selection_subject(args.mode, plan)} passed")
        margin_outcome = "passed"
        return 0
    except (KeyboardInterrupt, LayerTermination) as error:
        margin_outcome = "cancelled"
        retain_unsuccessful_stress_measurements(work, plan, "cancelled", error)
        if failure_trace_summary is None:
            with activate_ledger(action_ledger), runner_boundary(
                "cancellation"
            ), action_boundary(
                ActionKind.CANCELLATION,
                default_outcome=ActionOutcome.CANCELLED,
            ):
                pass
            action_ledger.mark_failure_boundary()
            write_failure_trace(error)
        work, _ = publish_vm_failure_artifacts(args.mode, work, retained)
        if segment is not None:
            segment.artifacts, segment.error = str(work), str(error)
        subject = repetition_subject(args, plan, repetition)
        print(
            f"{VM_RUN_STANDING} {subject} cancelled\n{failure_trace_summary}\n"
            f"artifacts retained at {work}",
            file=sys.stderr,
        )
        raise
    except (Exception, HostUnavailable) as error:
        if isinstance(error, HostUnavailable) and segment is None:
            margin_outcome = "host-unavailable"
            raise  # Acceptance preserves the host-condition path and failure slots.
        margin_outcome = "host-unavailable" if isinstance(error, HostUnavailable) or host_storage.storage_error(error) else "failed"
        disk_failure = host_storage.storage_error(error)
        retain_unsuccessful_stress_measurements(work, plan, "failed", error)
        if failure_trace_summary is None:
            action_ledger.mark_failure_boundary()
            write_failure_trace(error)
        work, replacements = publish_vm_failure_artifacts(
            args.mode, work, retained
        )
        if segment is not None:
            segment.artifacts = str(work)
            segment.error = rewritten_vm_failure(error, replacements)
        subject = repetition_subject(args, plan, repetition)
        trace = f"\n{failure_trace_summary}" if failure_trace_summary else ""
        print(
            f"{VM_RUN_STANDING} {subject} failed: "
            f"{rewritten_vm_failure(error, replacements)}{trace}\n"
            f"artifacts retained at {work}"
            f"{_focused_application_note(plan, staged_stand_ins(args))}",
            file=sys.stderr,
        )
        if disk_failure:
            return host_storage.report(error)
        if isinstance(error, HostUnavailable):
            print(f"SeedDesk host unusable: {error}", file=sys.stderr)
            return HOST_UNAVAILABLE_STATUS
        return 1
    finally:
        try:
            write_margins()
            try:
                if lease is not None:
                    lease.close()
            finally:
                if previous_artifact_descriptor is None:
                    try:
                        delattr(_ACTIVE_VM_ARTIFACT_RUN, "descriptor")
                    except AttributeError:
                        pass
                else:
                    _ACTIVE_VM_ARTIFACT_RUN.descriptor = previous_artifact_descriptor
                artifact_run.close()
                # SIGKILL cannot execute Python finally. After all inherited
                # guest descriptors close, this also retires that worker's inputs.
                run_vm_artifact_janitor()
            # Preserve the actual verdict after every observer and guest stopped.
            try:
                terminal_trace(diagnostic_directory, margin_outcome if margin_outcome != "incomplete" else "interrupted")
            except Exception as error:
                print(f"Raw diagnostic trace remains protected: {error}", file=sys.stderr)
            try:
                keep_run_records(work, (diagnostic_directory, diagnostic_margin.parent))
            except Exception as error:
                print(f"This failure's run records stay only in its clone: {error}", file=sys.stderr)

        finally:
            # Cleanup failures cannot strand this owner's descriptor. A free
            # lease then permits truthful interrupted recovery, never success.
            diagnostic_producer.close()


def _mode_arguments(args: argparse.Namespace, mode: str) -> argparse.Namespace:
    values = vars(args).copy()
    values.pop("modes", None)
    values["mode"] = mode
    return argparse.Namespace(**values)


def execute_vm_layer(
    args: argparse.Namespace,
    mode: str,
    session: ProvisionedImageSession,
    graphs: dict[str, VmScenarioGraph],
) -> int:
    mode_args = _mode_arguments(args, mode)
    with job_trace.span(f"{mode}: layer execution", kind="vm"):
        if getattr(mode_args, "keep_going", False):
            graph = graphs[mode]
            output = os.environ.get("SEEDDESK_JOB_OUTPUT_DIRECTORY")
            directory = Path(output) if output else ROOT / ".artifacts" / "vm-case-chains"
            directory.mkdir(parents=True, exist_ok=True)
            record = directory / "vm-case-chain.json" if output else directory / f"{mode}-{uuid.uuid4()}.json"
            chain = VmCaseChain(graph, graph.plan(selected_cases(mode_args)), record)
            print(f"{mode} VM keep-going case record: {record}", flush=True)
            try:
                return chain.run(
                    lambda segment: _run_vm_layer(mode_args, session, graphs, segment=segment),
                    host_unavailable=mode_scheduler.host_cannot_run_a_vm_layer,
                )
            finally:
                print(f"{mode} VM keep-going case record retained at {record}", flush=True)
        return _run_vm_layer(mode_args, session, graphs)


def spawn_vm_layer(
    args: argparse.Namespace,
    mode: str,
    session: ProvisionedImageSession,
    graphs: dict[str, VmScenarioGraph],
) -> mode_scheduler.ModeWorker:
    return mode_scheduler.spawn_worker(
        mode, lambda: execute_vm_layer(args, mode, session, graphs)
    )


def run_vm_modes(
    args: argparse.Namespace,
    modes: tuple[str, ...],
    session: ProvisionedImageSession,
    graphs: dict[str, VmScenarioGraph],
) -> int:
    """Run the named modes one after another, each in a guest of its own."""
    host_storage.check_vm(ROOT, artifact_store())
    prerequisites = {}
    if "vkms" in modes:
        prerequisites = {f"{mode}: layer execution": ["vkms: layer execution"]
                         for mode in modes[modes.index("vkms") + 1:]}
    job_trace.plan([f"{mode}: layer execution" for mode in modes],
                   prerequisites=prerequisites)
    return mode_scheduler.run_modes(
        modes,
        lambda mode: spawn_vm_layer(args, mode, session, graphs),
        workers=1,
    )


@contextmanager
def provisioned_image_session(modes: tuple[str, ...]):
    session: ProvisionedImageSession | None = None
    try:
        with job_trace.span("VM cache setup", kind="setup"):
            session = ProvisionedImageSession(modes)
        yield session
    finally:
        if session is not None:
            session.close()


def _run_vm_attempt(
    args: argparse.Namespace, graphs: dict[str, VmScenarioGraph]
) -> int:
    modes = tuple(args.modes)
    validate_case_selection(args, graphs)
    # Validate arguments before expensive GB-scale cache validation; forked workers re-check right
    # before guest launch to catch intervening path replacement.
    for mode in modes:
        mode_args = _mode_arguments(args, mode)
        validate_vm_arguments(mode_args)
    try:
        # Before a guest image is paid for: a diagnostic's failed runs have one
        # place, and this machine cannot run the attempt where it is not there.
        refusal = failure_store_refusal(ROOT)
        if refusal is not None:
            raise HostUnavailable(refusal)
        selected_guest_recipe()
        job_trace.plan(["VM cache setup", "VM layers"])
        with provisioned_image_session(modes) as session:
            with job_trace.span("VM layers", kind="vm"):
                return run_vm_modes(args, modes, session, graphs)
    except HostUnavailable as error:
        print(f"SeedDesk host unusable: {error}", file=sys.stderr)
        return HOST_UNAVAILABLE_STATUS
    except Exception as error:
        if host_storage.storage_error(error):
            run_vm_artifact_janitor()
            return host_storage.report(error)
        ARTIFACTS.mkdir(parents=True, exist_ok=True)
        run_vm_artifact_janitor()
        artifact_run = new_vm_artifact_directory(modes[0])
        work, retained = artifact_run.active, artifact_run.retained
        try:
            atomic_file.write_text(work / "validation-error.txt",
                vm_failure_detail(error, include_type=False), encoding="utf-8"
            )
            work, replacements = publish_vm_failure_artifacts(
                modes[0], work, retained
            )
        finally:
            artifact_run.close()
        print(
            f"{VM_RUN_STANDING} VM validation attempt failed: "
            f"{rewritten_vm_failure(error, replacements)}\n"
            f"artifacts retained at {work}",
            file=sys.stderr,
        )
        return 1


def validate_case_selection(
    args: argparse.Namespace, graphs: dict[str, VmScenarioGraph]
) -> None:
    modes = tuple(args.modes)
    if len(set(modes)) != len(modes):
        raise ValueError("a VM attempt cannot repeat a mode")
    selection = selected_cases(args)
    repetitions = getattr(args, "repeat", None)
    if getattr(args, "keep_going", False) and repetitions is not None:
        raise ValueError("--keep-going cannot be combined with --repeat")
    if repetitions is not None:
        if type(repetitions) is not int or not 1 <= repetitions <= MAX_REPETITIONS:
            raise ValueError(
                f"a VM repetition count must be between 1 and {MAX_REPETITIONS}"
            )
        if selection is None:
            raise ValueError(
                "repeating a VM case requires the case to repeat; add --case"
            )
        if len(selection) != 1:
            raise ValueError(
                "a VM repetition repeats exactly one case; select one --case"
            )
    elif any(
        getattr(args, name, None) is not None
        for name in ("repetition_first", "repetition_profile", "repetition_profile_plan", "repetition_seed")
    ):
        raise ValueError(
            "a repetition profile, seed, or first index needs --repeat"
        )
    if selection is None:
        return
    if len(modes) != 1:
        raise ValueError("a diagnostic case requires exactly one VM mode")
    graphs[modes[0]].plan(selection)
    if repetitions is not None:
        # Refuse a case the graph cannot honestly repeat before anything is
        # built, rather than after a whole prerequisite closure has run.
        request = requested_repetitions(args)
        graphs[modes[0]].repetition_plan(selection[0])
        # Settle the seed here, in the attempt process, so the seed a person
        # reads in the report is the one every forked layer actually used.
        args.repetition_seed = request.seed
