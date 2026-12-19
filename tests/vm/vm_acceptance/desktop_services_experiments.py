from __future__ import annotations
from .guest_recipes import selected_guest_recipe
from .guest_facts import discover_guest_executable
import re
import shlex
from .activation import verify_xdg_activation_and_focus_policy
from .core import require
from .journal import journal_event_count, wait_for_journal
from .keyboard import press_key
from .operation import operation_scope
from .polkit_services import OwnedPolkitCheck, PolkitPrompt, reset_authentication_tally
from .file_chooser_portal import verify_application_file_chooser_portal
from .terminal import type_terminal_command
from .visual import (
    frames_differ_beyond_the_caret_and_clock, ppm_color_count, ppm_summary, settle_frame,
)
from .visual_constants import (
    ACTION_OUTCOME_TIMEOUT, DESKTOP_STATE_PATH, LOCK_CURTAIN_COLOR, MENU_BAR_COLOR,
    POLKIT_BUTTON_COLOR, POLKIT_PANEL_COLOR, POLKIT_PANEL_DRAWN, SEEDTERM_APPLICATION_ID,
)
from .xwayland import verify_the_desktop_login_session
from .focused_desktop_fixtures import (
    FileChooserPortal, FocusedDesktopExperiment, LoginSession, MapInputGpuCanary,
    SessionPolkitAuth, XdgActivation,
)
from .experiment_binding import ExperimentBinding

_VULKAN_DEVICE_TYPE = re.compile(r"deviceType\s*=\s*PHYSICAL_DEVICE_TYPE_([A-Z_]+)")

def _has_hardware_vulkan_device(summary: str) -> bool:
    return any(kind != "CPU" for kind in _VULKAN_DEVICE_TYPE.findall(summary))

def polkit_prompt_drawn(frame, *, settled=False) -> bool:
    """Check frame for the trusted auth prompt: requires both `LOCK_CURTAIN_COLOR` (>50%) and
    `POLKIT_PANEL_COLOR` (curtain alone is lock screen), plus unshaded `POLKIT_BUTTON_COLOR`
    (>10,000 px) when `settled=True` since the panel draws before buttons settle.
    """
    total = ppm_summary(frame)[0]
    return (
        ppm_color_count(frame, LOCK_CURTAIN_COLOR, tolerance=2) > total * 0.5
        and ppm_color_count(frame, POLKIT_PANEL_COLOR, tolerance=2)
        > POLKIT_PANEL_DRAWN
        # The buttons' resting face, before the arrival shade is composed over
        # it. The two 170-by-42 buttons leave over 10,000 fill pixels after
        # their labels and borders; a shaded frame has none of this colour.
        and (not settled or ppm_color_count(frame, POLKIT_BUTTON_COLOR, tolerance=2) > 10_000)
    )

def verify_session_polkit_authentication(guest, journal, *, terminal, bridge, deadline):
    journal, ready = wait_for_journal(
        guest, journal, lambda log: "polkit_agent_ready" in log, 15.0,
    )
    require(
        ready,
        "the desktop registered no authentication agent for its login session",
        "start the generation-owned system-bus agent after the first valid restore",
        "journalctl -t seeddesk -o cat; loginctl session-status",
    )

    def begin(check, name, caller_name=None):
        reset_authentication_tally(guest, name)
        with operation_scope(deadline.cap(15), guest=guest) as bound:
            prompt = check.begin(deadline=bound, caller_name=caller_name)
            frame = settle_frame(
                guest, f"desktop-polkit-{name}",
                lambda frame: polkit_prompt_drawn(frame, settled=True),
                interval=0.2, deadline_seconds=bound.remaining,
            )
            check.require_prompt(prompt, bound)
            require(
                polkit_prompt_drawn(frame),
                f"the {name} PolicyKit request produced no trusted desktop prompt",
                "route the system authority's request to the active generation and draw its trusted modal prompt",
                f"open {frame}; journalctl -t seeddesk -o cat; systemctl status polkit.service",
            )
            return prompt, frame

    with OwnedPolkitCheck(guest, terminal, bridge) as check:
        prompt, trusted = begin(check, "cancel", caller_name="pkcheck")
        check.press(prompt, "esc", deadline=deadline)
        require(
            check.finish(deadline=deadline.cap(15)).completion.status == 3,
            "dismissing the trusted prompt did not cancel the requesting PolicyKit check",
            "propagate cancellation through the relay, helper, and system authority",
            "journalctl -t seeddesk -o cat",
        )

    identity_count = journal_event_count(
        journal, "desktop_service_request_received", application_id=SEEDTERM_APPLICATION_ID,
    )
    with OwnedPolkitCheck(guest, terminal, bridge) as check:
        prompt, spoofed = begin(check, "spoof", caller_name="forged-control-center")
        require(
            not frames_differ_beyond_the_caret_and_clock(trusted, spoofed),
            "an application-supplied process name changed the identity in the trusted prompt",
            "derive the displayed identity only from the broker's tracked process tree",
            f"open {trusted}; open {spoofed}; journalctl -t seeddesk -o cat",
        )
        check.press(prompt, "esc", deadline=deadline)
        require(
            check.finish(deadline=deadline.cap(15)).completion.status == 3,
            "the spoofing probe did not end as a cancelled PolicyKit check",
            "ignore caller-controlled process names and preserve ordinary cancellation",
            "journalctl -t seeddesk -o cat",
        )
    journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    require(
        journal_event_count(journal,
            "desktop_service_request_received", application_id=SEEDTERM_APPLICATION_ID)
        >= identity_count + 2 and "forged-control-center" not in journal,
        "the broker did not retain SeedTerm's immutable identity for the authentication checks",
        "resolve the PolicyKit subject through the broker-owned launch before showing it",
        "journalctl -t seeddesk -o cat | grep desktop_service_request_received",
    )

    wrong_secret = "SeedDeskWrong734"
    with OwnedPolkitCheck(guest, terminal, bridge) as check:
        prompt, _ = begin(check, "wrong")
        check.type_credential(prompt, wrong_secret, deadline=deadline)
        check.press(prompt, "ret", deadline=deadline)
        with operation_scope(deadline.cap(ACTION_OUTCOME_TIMEOUT), guest=guest) as retry_bound:
            outcome = check.retry_or_result(prompt, deadline=retry_bound)
            if isinstance(outcome, PolkitPrompt):
                retried = settle_frame(
                    guest, "desktop-polkit-wrong-retry", polkit_prompt_drawn,
                    interval=0.2, deadline_seconds=retry_bound.remaining,
                )
                check.require_prompt(outcome, retry_bound)
                require(
                    polkit_prompt_drawn(retried),
                    "a wrong credential neither failed nor produced PolicyKit's retry prompt",
                    "continue the bounded PAM conversation until failure, retry, or cancellation",
                    f"open {retried}; journalctl -t seeddesk -o cat; {selected_guest_recipe().authentication_log_command}",
                )
                check.press(outcome, "esc", deadline=retry_bound)
        if isinstance(outcome, PolkitPrompt):
            outcome = check.finish(deadline=deadline.cap(15))
        require(
            outcome.completion.status in (1, 3),
            "the wrong PolicyKit credential ended without a rejection or cancellation",
            "send each credential only to polkit-agent-helper and honor PAM's result",
            selected_guest_recipe().authentication_log_command,
        )

    with OwnedPolkitCheck(guest, terminal, bridge) as check:
        prompt, _ = begin(check, "correct")
        check.type_credential(prompt, selected_guest_recipe().password, deadline=deadline)
        check.press(prompt, "ret", deadline=deadline)
        require(
            check.finish(deadline=deadline.cap(15)).completion.status == 0,
            "the signed-in guest's correct credential did not authorize the PolicyKit action",
            "authenticate the permitted session identity through the installed PAM stack",
            selected_guest_recipe().authentication_log_command,
        )

    # Preserve the real lock-over-pending-check and PAM unlock witness.
    lock_secret = "SeedDeskLock734"
    with OwnedPolkitCheck(guest, terminal, bridge) as check:
        prompt, _ = begin(check, "lock")
        check.type_credential(prompt, lock_secret, deadline=deadline)
        check.press(prompt, "meta_l-l", deadline=deadline)
        require(
            check.finish(deadline=deadline.cap(15)).completion.status == 3,
            "locking the session did not cancel the original PolicyKit check",
            "cancel authentication before putting the exclusive lock curtain up",
            "journalctl -t seeddesk -o cat",
        )
    locked = settle_frame(
        guest,
        "desktop-polkit-locked",
        lambda frame: ppm_color_count(frame, LOCK_CURTAIN_COLOR, tolerance=2)
        > ppm_summary(frame)[0] * 0.9,
        interval=0.2,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    require(
        ppm_color_count(locked, LOCK_CURTAIN_COLOR, tolerance=2)
        > ppm_summary(locked)[0] * 0.9
        and ppm_color_count(locked, POLKIT_PANEL_COLOR, tolerance=2)
        < POLKIT_PANEL_DRAWN,
        "the authentication prompt remained visible above the lock curtain",
        "drop its display and credential state atomically before drawing the lock screen",
        f"open {locked}; journalctl -t seeddesk -o cat",
    )
    reset_authentication_tally(guest, "unlock")
    bridge.ensure_unlocked(deadline=deadline.cap(ACTION_OUTCOME_TIMEOUT))
    unlocked = settle_frame(
        guest, "desktop-polkit-lock-unlocked",
        lambda frame: ppm_color_count(frame, MENU_BAR_COLOR, tolerance=2) > 5000,
        interval=0.1, deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    require(
        ppm_color_count(unlocked, MENU_BAR_COLOR, tolerance=2) > 5000
        and ppm_color_count(unlocked, LOCK_CURTAIN_COLOR, tolerance=2)
        < ppm_summary(unlocked)[0] * 0.5,
        "the account could not unlock over the cancelled PolicyKit check",
        "keep password delivery independent of the cancelled authentication",
        f"open {locked} and {unlocked}; journalctl -t seeddesk -o cat",
    )

    sensitive = (wrong_secret, lock_secret, selected_guest_recipe().password)
    logs = guest.ssh(
        "sudo journalctl -b --no-pager -o cat; "
        + selected_guest_recipe().authentication_log_command,
        check=False,
    ).stdout
    state = guest.ssh(
        f"cat {DESKTOP_STATE_PATH} 2>/dev/null || true", check=False
    ).stdout
    require(
        all(secret not in logs and secret not in state for secret in sensitive),
        "an authentication credential appeared in the journal, authentication log, or desktop state",
        "keep password characters only in the wiped process-local buffer and helper pipe",
        f"journalctl -b --no-pager; {selected_guest_recipe().authentication_log_command}; cat {DESKTOP_STATE_PATH}",
    )
    return guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout

def bind_desktop_services_experiments(guest, backend):
    def map_input_and_gpu_canary(parameters, *, deadline):
        with operation_scope(deadline, guest=guest) as bound:
            journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
            mapped = journal.count('"event":"application_mapped"')
            press_key(guest, "meta_l-q")
            journal, seedterm_mapped = wait_for_journal(
                guest,
                journal,
                lambda log: log.count('"event":"application_mapped"') > mapped
                and '"application_id":"seedterm"' in log,
                bound.remaining,
            )
            require(
                seedterm_mapped,
                "Super+Q did not map SeedTerm in the focused desktop layer",
                "inspect generation shortcut dispatch and application placement",
                "journalctl -t seeddesk -o cat",
            )
            # That the mapped window is drawn and takes the keyboard is the
            # canary's own evidence below: `gpu-canary` is typed into this
            # terminal, and the canary's colour has to reach the scanout.

            # Verify `gpu-canary` is absent from system PATH; SeedTerm catalog commands resolve via
            # a private launcher link, so the broker must see a distinct `gpu-canary` launch rather
            # than a SeedTerm descendant.
            system_command = guest.ssh(
                "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin "
                "command -v gpu-canary",
                check=False,
            )
            require(
                system_command.returncode != 0,
                f"the GPU canary unexpectedly exists on the guest's system PATH: {system_command.stdout!r}",
                "keep repository app commands in SeedTerm's private runtime directory",
                "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin command -v gpu-canary",
            )
            journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
            canary_mapped = journal_event_count(
                journal, "application_mapped", application_id="gpu-canary"
            )
            canary_gpu_started = journal.count("gpu-canary: GPU rendering on ")
            canary_gpu_unavailable = journal.count(
                "gpu-canary: GPU rendering is unavailable; using software rendering"
            )
            canary_gpu_stopped = journal.count("gpu-canary: the GPU renderer stopped")
            canary_journal_start = len(journal)
            recipe = selected_guest_recipe()
            vulkaninfo = discover_guest_executable(guest, recipe.executable_candidates["vulkaninfo"])
            vulkan_command = guest.ssh("test -x " + shlex.quote(vulkaninfo), check=False)
            require(
                vulkan_command.returncode == 0,
                "the GPU acceptance canary has no Vulkan capability probe",
                f"keep {recipe.vulkan_package} in the provisioned guest package set",
                recipe.package_queries.describe(recipe.vulkan_package),
            )
            vulkan_probe = guest.ssh(
                "XDG_RUNTIME_DIR=/run/user/$(id -u) " + shlex.quote(vulkaninfo) + " --summary 2>&1",
                check=False,
            )
            hardware_vulkan = _has_hardware_vulkan_device(vulkan_probe.stdout)
            # Portable VM exposes scanout-only virtio without virgl/Venus (Mesa reports llvmpipe),
            # so assert CPU Vulkan is not labeled GPU rendering; when hardware Vulkan exists,
            # require its render pass to reach scanout. Catalog commands take no args.
            type_terminal_command(guest, "gpu-canary")
            journal, canary_launched = wait_for_journal(
                guest,
                journal,
                lambda log: journal_event_count(
                    log, "application_mapped", application_id="gpu-canary"
                )
                > canary_mapped
                and (
                    log.count("gpu-canary: GPU rendering on ") > canary_gpu_started
                    or log.count(
                        "gpu-canary: GPU rendering is unavailable; using software rendering"
                    )
                    > canary_gpu_unavailable
                ),
                bound.remaining,
            )
            require(
                canary_launched,
                "typing gpu-canary in SeedTerm did not map with a resolved renderer",
                "inspect the canary's Vulkan startup and SeedTerm's generation-owned application launcher",
                "journalctl -t seeddesk -o cat; ps -U seedtest -o pid,ppid,args",
            )
            gpu_active = journal.count("gpu-canary: GPU rendering on ") > canary_gpu_started
            launch_journal = journal[canary_journal_start:]
            if hardware_vulkan:
                require(
                    gpu_active,
                    "the GPU canary ignored the hardware Vulkan device exposed to applications",
                    "use the shared GPU presenter and keep the render node available inside the application sandbox",
                    f"vulkaninfo --summary returned {vulkan_probe.returncode}: {vulkan_probe.stdout!r}; journalctl -t seeddesk --no-pager -o cat",
                )
            if gpu_active:
                require(
                    hardware_vulkan,
                    "the GPU canary described a CPU-only Vulkan implementation as GPU rendering",
                    "reject wgpu CPU adapters in every production presenter",
                    f"vulkaninfo --summary returned {vulkan_probe.returncode}: {vulkan_probe.stdout!r}; journalctl -t seeddesk --no-pager -o cat",
                )
                require(
                    "presenting directly" in launch_journal
                    or "copying completed frames through Wayland shared memory" in launch_journal,
                    "the GPU canary opened a GPU without identifying how completed frames reach Wayland",
                    "retain the shared presenter's direct and compatibility path decision",
                    "journalctl -t seeddesk --no-pager -o cat",
                )
            else:
                require(
                    "no hardware GPU was found" in launch_journal
                    or "no Vulkan GPU was found" in launch_journal,
                    "the GPU canary's VM fallback was not caused by the lab's known lack "
                    "of a hardware Vulkan adapter",
                    "preserve the GPU path and refuse only CPU Vulkan implementations such as llvmpipe",
                    "journalctl -t seeddesk --no-pager -o cat; lspci -nnk",
                )
            canary_frame = settle_frame(
                guest,
                "desktop-focused-gpu-canary-gpu"
                if gpu_active
                else "desktop-focused-gpu-canary-software-fallback",
                lambda frame: ppm_color_count(frame, (255, 192, 74), tolerance=2) > 100,
                interval=0.25,
                deadline_seconds=min(ACTION_OUTCOME_TIMEOUT, bound.remaining),
            )
            require(
                ppm_color_count(canary_frame, (255, 192, 74), tolerance=2) > 100,
                "the GPU canary's resolved renderer put no canary colour on screen",
                "inspect its Vulkan or software render pass, Wayland presentation, and process output",
                f"open {canary_frame}; journalctl --no-pager -o cat",
            )
            journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
            if gpu_active:
                require(
                    journal.count("gpu-canary: the GPU renderer stopped") == canary_gpu_stopped,
                    "the GPU canary fell back to software after its GPU renderer started",
                    "inspect its Vulkan device and Wayland surface errors",
                    "journalctl -t seeddesk --no-pager -o cat",
                )
            canary_unmapped = journal_event_count(
                journal, "application_unmapped", application_id="gpu-canary"
            )
            press_key(guest, "alt-f4")
            journal, canary_closed = wait_for_journal(
                guest,
                journal,
                lambda log: journal_event_count(
                    log, "application_unmapped", application_id="gpu-canary"
                )
                > canary_unmapped,
                bound.remaining,
            )
            require(
                canary_closed,
                "the focused layer could not close the app launched from SeedTerm",
                "preserve the catalog launch's independent window and close path",
                "journalctl -t seeddesk -o cat | grep application_unmapped",
            )

            seedterm_unmapped = len(
                re.findall(
                    r'"event":"application_unmapped"[^\n]*"application_id":"seedterm"',
                    journal,
                )
            )
            press_key(guest, "alt-f4")
            journal, seedterm_closed = wait_for_journal(
                guest,
                journal,
                lambda log: len(
                    re.findall(
                        r'"event":"application_unmapped"[^\n]*"application_id":"seedterm"',
                        log,
                    )
                )
                > seedterm_unmapped,
                bound.remaining,
            )
            require(
                seedterm_closed,
                "the focused layer could not close SeedTerm after proving its shortcut",
                "route Alt+F4 through the ordinary client close request",
                "journalctl -t seeddesk -o cat | grep application_unmapped",
            )

            return seedterm_closed

    def file_chooser_portal(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            verify_application_file_chooser_portal(
                guest, parameters.desktop_uid, parameters.terminal_bus
            )

    def login_session(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            verify_the_desktop_login_session(guest, parameters.desktop_uid)

    def session_polkit_auth(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            journal = guest.ssh(
                "sudo journalctl -t seeddesk --no-pager -o cat"
            ).stdout
            return verify_session_polkit_authentication(
                guest, journal, terminal=backend.scratch["terminal"],
                bridge=backend._bridge, deadline=deadline,
            )

    def xdg_activation(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            return verify_xdg_activation_and_focus_policy(
                guest, terminal=backend.scratch["terminal"], bridge=backend._bridge,
                deadline=deadline,
            )

    return {
        FocusedDesktopExperiment.MAP_INPUT_AND_GPU_CANARY: ExperimentBinding(MapInputGpuCanary, map_input_and_gpu_canary),
        FocusedDesktopExperiment.FILE_CHOOSER_PORTAL: ExperimentBinding(FileChooserPortal, file_chooser_portal),
        FocusedDesktopExperiment.LOGIN_SESSION: ExperimentBinding(LoginSession, login_session),
        FocusedDesktopExperiment.SESSION_POLKIT_AUTH: ExperimentBinding(SessionPolkitAuth, session_polkit_auth),
        FocusedDesktopExperiment.XDG_ACTIVATION: ExperimentBinding(XdgActivation, xdg_activation),
    }
