from __future__ import annotations

from collections.abc import Callable
import contextlib
from pathlib import Path
import json
import os
import re
import shlex
import time
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .guest import Guest


from .margins import MarginKind, bounded_wait
from .operation import event_seconds, suspend_operation
from .configuration import (
    AGENT_MODELS,
    BACKEND_ACCENTS,
    MUTATOR_CHAT_SPEND_TIMEOUT_SECONDS,
    MUTATOR_CHAT_START_TIMEOUT_SECONDS,
    MUTATOR_DIAGNOSTIC_TIMEOUT_SECONDS,
    PROVIDER_ACTIVITY_LINES,
    PROVIDER_ACTIVITY_MARKER,
)
from .core import require
from .journal import (
    journal_snapshot,
    journal_event_count,
    wait_for_guest_path,
    wait_for_journal,
)
from .application_focus import focus_owned_window
from .keyboard import (
    press_key,
    type_text,
)
from .pointer import click_left
from .mutator_pointer import (
    click_mutator_position,
    click_mutator_position_with_relative_traversal,
    mutator_window_width,
)
from .terminal import type_terminal_command
from .visual import (
    frames_differ_beyond_the_caret_and_clock,
    ppm_color_count,
    settle_caret,
    settle_frame,
    widget_picker_caption,
    widget_picker_selection_changed,
)
from .visual_constants import (
    ACTION_OUTCOME_TIMEOUT,
    MUTATOR_POINT_CENTER_FROM_RIGHT,
    MUTATOR_POINT_CENTER_Y,
    POINT_TRIGGER_PRESSED,
    WIDGET_PICK_ANSWERED,
)

def await_mutator_diagnostic(
    guest: Guest,
    journal: str,
    condition: Callable[[str], bool],
    failure: str,
    repair: str,
    *,
    timeout_seconds: float | None = None,
) -> str:
    """
    Mutator clicks precede their journald flush; callers wait across `CHAT_CONTROL_IO_TIMEOUT`
    retries and cleanup-lock releases across 4 layers sharing one host.
    `wait_for_journal` widens the budget (already bumped twice for loaded gates) and caps it to the
    active operation.
    """
    if timeout_seconds is None:
        timeout_seconds = MUTATOR_DIAGNOSTIC_TIMEOUT_SECONDS
    journal, _ = wait_for_journal(guest, journal, condition, timeout_seconds)
    require(
        condition(journal),
        failure,
        repair,
        "journalctl -t seeddesk -o cat",
    )
    return journal


def mutator_chat_created_count(
    journal: str, chat_id: int, backend: str, model: str
) -> int:
    """Match `backend` and `model` with lookaheads instead of adjacency so adding new durable
    identity fields to creation diagnostics does not break parsing.
    """
    pattern = (
        rf"mutator_chat_created(?:_deferred)? chat={chat_id}"
        rf"(?= [^\n]*backend={re.escape(backend)}(?: |$))"
        rf"(?= [^\n]*model={re.escape(model)}(?: |$))[^\n]*"
    )
    return len(re.findall(pattern, journal))


def start_chat_with_model(
    guest: Guest,
    journal: str,
    model: str,
    chat_id: int,
    *,
    project_root: str = "/home/seedtest/SeedDesk",
    prove_deferred: bool = True,
) -> str:
    backend, target = AGENT_MODELS[model]
    if type(prove_deferred) is not bool or (not prove_deferred and backend != "codex"):
        raise ValueError("only the qualified Codex picker may omit its deferred-workspace duplicate")
    ready = f"mutator_chat_ready chat={chat_id} backend={backend}"
    ready_before = journal.count(ready)
    created_before = mutator_chat_created_count(journal, chat_id, backend, model)
    layout_pattern = r"mutator_picker_opened ([^\n]+)"
    prior_layouts = len(re.findall(layout_pattern, journal))
    journal = click_mutator_position(guest, (110, 43), "Some(NewChat)")
    journal, _ = wait_for_journal(
        guest,
        journal,
        lambda log: len(re.findall(layout_pattern, log)) > prior_layouts,
        ACTION_OUTCOME_TIMEOUT,
    )
    layouts = re.findall(layout_pattern, journal)
    require(
        len(layouts) > prior_layouts,
        "(+) New Chat did not open the backend picker",
        "inspect Mutator sidebar hit testing and picker diagnostics",
        "journalctl -t seeddesk -o cat",
    )
    # Layout and drawing are covered by native Mutator tests
    # (`the_picker_wraps_every_declared_model_in_its_catalog_rows`,
    # `the_picker_stays_inside_the_smallest_allowed_window`,
    # `the_picker_draws_every_backend_and_its_choice_leaves_a_deferred_chat`).
    # Wait for scanout because the open-picker diagnostic precedes presentation, so an immediate
    # click would land on the prior frame.
    settle_frame(
        guest,
        f"mutator-picker-{model}-{chat_id}",
        lambda frame: ppm_color_count(frame, BACKEND_ACCENTS["codex"], tolerance=2) > 500,
        interval=0.25,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    options = dict(entry.split("=", 1) for entry in layouts[-1].split())
    require(
        model in options,
        f"the Mutator picker does not offer {model}",
        "inspect the declared Mutator agent models",
        "journalctl -t seeddesk -o cat",
    )
    x, y, width, height = (int(value) for value in options[model].split(","))
    journal = click_mutator_position(
        guest,
        (x + width // 2, y + height // 2),
        f"Some(ChooseAgent({target}))",
    )
    journal, _ = wait_for_journal(
        guest,
        journal,
        lambda log: mutator_chat_created_count(log, chat_id, backend, model)
        > created_before,
        # Written for a quiet machine; `wait_for_journal` makes it generous,
        # and a guest whose disk shares a saturated host drive took 14
        # seconds for one durable chat record and more than 30 for the next.
        MUTATOR_CHAT_START_TIMEOUT_SECONDS,
    )
    deferred = re.findall(
        rf"mutator_chat_created_deferred chat={chat_id} "
        rf"identity=([0-9a-f]{{32}}) backend={re.escape(backend)} "
        rf"model={re.escape(model)} [^\n]*",
        journal,
    )
    identity = deferred[-1] if deferred else ""
    require(
        mutator_chat_created_count(journal, chat_id, backend, model) > created_before
        and identity
        and journal.count(ready) == ready_before
        and (not prove_deferred or deferred_workspace_is_absent(guest, identity, project_root)),
        f"choosing {model} did not leave chat {chat_id} as a deferred record",
        "record the chat without creating its branch, worktree, host, or provider until its first send",
        "journalctl -t seeddesk -o cat; git worktree list; ps -ef --forest",
    )
    return journal


# The directory name of the project a session opens when its case names none:
# `launch_command`'s own default. A chat's worktree is kept below a directory
# of that name, which is how its creation diagnostic says whose chat it is.
DEFAULT_PROJECT_NAME = "SeedDesk"


def chat_identity(
    journal: str, chat_id: int, worktree_repository: str = DEFAULT_PROJECT_NAME
) -> str:
    """
    Chat numbers are window-local starting at 1, so replacement sessions in the journal can contain
    duplicate `chat=1` lines.
    Scope by worktree repository (`DEFAULT_PROJECT_NAME` when unnamed) rather than process listings,
    avoiding cross-window ambiguity and startup races.
    """
    worktree_scope = (
        rf"(?=[^\n]*worktree=[^ \n]*/{re.escape(worktree_repository)}/"
        rf"chat-{chat_id}-[0-9a-f]{{32}}(?: |$))"
    )
    identities = re.findall(
        rf"mutator_chat_created(?:_deferred)? chat={chat_id} {worktree_scope}[^\n]*"
        rf"branch=mutator/([0-9a-f]{{32}})/chat-{chat_id}",
        journal,
    )
    require(
        len(identities) == 1,
        f"chat {chat_id} did not announce its unique branch identity",
        "keep the mutator_chat_created diagnostic naming the chat's UUID branch",
        "journalctl -t seeddesk -o cat",
    )
    return identities[0]


def prepared_sidecar_path(
    identity: str, project_root: str = "/home/seedtest/SeedDesk"
) -> str:
    return f"{project_root}/.git/seeddesk/mutator-chats/{identity}.prepared"


def workspace_materialized_sidecar_path(
    identity: str, project_root: str = "/home/seedtest/SeedDesk"
) -> str:
    return (
        f"{project_root}/.git/seeddesk/mutator-chats/"
        f"{identity}.workspace-materialized"
    )


def deferred_workspace_is_absent(
    guest: Guest,
    identity: str,
    project_root: str = "/home/seedtest/SeedDesk",
) -> bool:
    """A never-sent chat owns records, but no branch, checkout, or marker.

    Sample all three negative facts in one ordered guest command. They are one
    invariant at one observation boundary; separate SSH channels only widened
    the race between them and multiplied transport round trips.
    """
    repository = Path(project_root).name
    namespace = f"/home/seedtest/.seeddesk-mutator-worktrees/{repository}"
    marker = workspace_materialized_sidecar_path(identity, project_root)
    worktree_lookup = (
        f"find {shlex.quote(namespace)} -mindepth 1 -maxdepth 1 "
        f"-name {shlex.quote(f'*-{identity}')} -print -quit"
    )
    branch_lookup = (
        f"git -C {shlex.quote(project_root)} for-each-ref "
        f"--format={shlex.quote('%(refname)')} "
        f"{shlex.quote(f'refs/heads/mutator/{identity}/')}"
    )
    answer = guest.ssh(
        f"(test ! -d {shlex.quote(namespace)} || "
        f"test -z \"$({worktree_lookup})\") && "
        f"test -z \"$({branch_lookup})\" && "
        f"test ! -e {shlex.quote(marker)}",
        check=False,
    )
    return answer.returncode == 0


def transcript_path(identity: str, project_root: str = "/home/seedtest/SeedDesk") -> str:
    return f"{project_root}/.git/seeddesk/mutator-chats/{identity}.jsonl"


def fake_provider_activity_command(
    marker: str | Path = PROVIDER_ACTIVITY_MARKER,
) -> str:
    arguments = " \\\n".join(
        f"  {shlex.quote(line)}" for line in PROVIDER_ACTIVITY_LINES
    )
    return (
        "printf '%s\\n' \\\n"
        f"{arguments} \\\n"
        f"  > {shlex.quote(os.fspath(marker))}"  # atomic-write: exempt read only after the fake provider exited (test_vm_harness)
    )


def prepared_messages(
    guest: Guest,
    identity: str,
    project_root: str = "/home/seedtest/SeedDesk",
) -> list[str] | None:
    stored = guest.ssh(
        f"cat {prepared_sidecar_path(identity, project_root)}", check=False
    )
    if stored.returncode != 0:
        return None
    try:
        return json.loads(stored.stdout)
    except json.JSONDecodeError:
        return None


def settled_prepared_messages(
    guest: Guest,
    identity: str,
    expected: list[str],
    seconds: float = 20,
    project_root: str = "/home/seedtest/SeedDesk",
) -> list[str] | None:
    """
    `mutator_chat_prepared` is logged before the sidecar is written; if workspace cleanup holds the
    chat lock, `prepared_unstored` defers writing to a later pass.
    Poll the sidecar directly so 4-guest host load does not turn this ordering into a false
    prepared-message failure.
    """
    with bounded_wait(MarginKind.MUTATOR_STATE, seconds) as wait:
        stored = prepared_messages(guest, identity, project_root)
        while stored != expected and not wait.expired:
            time.sleep(0.25)
            stored = prepared_messages(guest, identity, project_root)
        wait.matched = stored == expected
        return stored


def spend_sidecar_path(identity: str) -> str:
    return f"/home/seedtest/SeedDesk/.git/seeddesk/mutator-chats/{identity}.spend"


def chat_spend(guest: Guest, identity: str) -> dict | None:
    stored = guest.ssh(f"cat {spend_sidecar_path(identity)}", check=False)
    if stored.returncode != 0:
        return None
    try:
        record = json.loads(stored.stdout)
    except json.JSONDecodeError:
        return None
    if not isinstance(record, dict) or record.get("schema") != 2:
        return None
    spend = record.get("spend")
    return spend if isinstance(spend, dict) else None


def require_chat_cost(
    guest: Guest,
    identity: str,
    *,
    claude_usd: float,
    codex_usd: dict[str, float],
    what: str,
) -> None:
    """Spend is written on the next store poll after a turn, or a later poll if the isolated chat
    host is momentarily silent under full-route load; wait the product's host-recovery budget.
    """
    spend = None
    with bounded_wait(
        MarginKind.MUTATOR_STATE, event_seconds(MUTATOR_CHAT_SPEND_TIMEOUT_SECONDS, "the chat's recorded cost")
    ) as wait:
        while not wait.expired:
            spend = chat_spend(guest, identity)
            if spend is not None:
                wait.matched = True
                break
            time.sleep(0.2)
    require(
        spend is not None,
        f"{what} recorded no cost at all",
        "record what a chat has spent in its own store sidecar",
        f"ls -l /home/seedtest/SeedDesk/.git/seeddesk/mutator-chats; "
        f"cat {spend_sidecar_path(identity)}",
    )
    recorded_claude = float(spend.get("claude_usd") or 0.0)
    recorded_codex = {
        model: float(usd) for model, usd in (spend.get("codex_usd") or {}).items()
    }
    require(
        abs(recorded_claude - claude_usd) < 1e-9
        and recorded_codex.keys() == codex_usd.keys()
        and all(
            abs(recorded_codex[model] - usd) < 1e-9 for model, usd in codex_usd.items()
        ),
        f"{what} recorded {spend!r} instead of "
        f"claude_usd={claude_usd} codex_usd={codex_usd}",
        "add up what Claude reports spending and price what Codex reports using, "
        "per model, exactly once per turn",
        f"cat {spend_sidecar_path(identity)}",
    )


def prepare_chat_messages(
    guest: Guest,
    journal: str,
    chat_id: int,
    texts: list[str],
    *,
    project_root: str = "/home/seedtest/SeedDesk",
) -> str:
    """Stage opening messages with Enter without sending; each moves out of the input into the
    durable prepared sidecar so drafts survive across windows and reboots.
    """
    identity = chat_identity(journal, chat_id, Path(project_root).name)
    delta = rf"mutator_stream_delta bytes=\d+ chat={chat_id} "
    answered = len(re.findall(delta, journal))
    for count, text in enumerate(texts, start=1):
        prepared = texts[:count]
        type_terminal_command(guest, text)
        journal = await_mutator_diagnostic(
            guest,
            journal,
            lambda log, count=count, prepared=prepared: (
                f"mutator_chat_prepared chat={identity} messages={count} "
                f"bytes={sum(len(message) for message in prepared)}" in log
            ),
            f"Enter {count} in chat {chat_id} prepared no message",
            "prepare every message written into a chat that has not spoken and store "
            "it beside the chat's log",
        )
        require(
            settled_prepared_messages(
                guest, identity, prepared, project_root=project_root
            ) == prepared,
            f"chat {chat_id} did not store {prepared!r} as the messages it is to open with",
            "store the prepared messages whole, in writing order, in the chat's own sidecar",
            f"ls -l {shlex.quote(project_root)}/.git/seeddesk/mutator-chats; "
            f"cat {prepared_sidecar_path(identity, project_root)}; "
            "journalctl -t seeddesk -o cat | grep mutator_chat_prepared_unstored",
        )
    require(
        len(re.findall(delta, journal)) == answered
        and deferred_workspace_is_absent(guest, identity, project_root),
        f"preparing chat {chat_id}'s opening started its agent or workspace",
        "keep prepared messages as small durable records until the empty Enter sends them",
        "journalctl -t seeddesk -o cat; git worktree list; git branch --list 'mutator/*'",
    )
    return journal


def send_first_chat_message(
    guest: Guest,
    journal: str,
    chat_id: int,
    text: str,
    *,
    project_root: str = "/home/seedtest/SeedDesk",
) -> str:
    """Sending requires two Enters: the first prepares the message (must not reach the agent), and
    an empty second Enter submits it.
    """
    identity = chat_identity(journal, chat_id, Path(project_root).name)
    worktree = chat_worktree(journal, chat_id, Path(project_root).name)
    prepared_sidecar = prepared_sidecar_path(identity, project_root)
    journal = prepare_chat_messages(
        guest, journal, chat_id, [text], project_root=project_root
    )
    press_key(guest, "ret")
    journal = await_mutator_diagnostic(
        guest,
        journal,
        lambda log: f"mutator_chat_prepared_sent chat={identity} messages=1" in log,
        f"the empty Enter in chat {chat_id} did not send the message the first prepared",
        "send everything a chat has prepared on the Enter that finds its field empty",
    )
    # `start_prepared_conversation` logs before submission, and the sidecar is retired by whichever
    # of the sending window or spend pass finishes first; wait for the file to disappear rather than
    # racing either announcement.
    given_up = wait_for_guest_path(
        guest, prepared_sidecar, present=False, seconds=30.0
    )
    # Check `transcript_path` only after the sidecar wait (outside operation budget via
    # `suspend_operation()` on timeout) to distinguish "never spoke" from "spoke but retirement
    # failed" at one consistent instant.
    with contextlib.nullcontext() if given_up else suspend_operation():
        spoke = (
            guest.ssh(
                f"test -s {transcript_path(identity, project_root)}", check=False
            ).returncode == 0
        )
    require(
        given_up or not spoke,
        f"chat {chat_id} spoke and still holds the prepared sidecar of what it said",
        "give up the prepared sidecar once the chat has spoken",
        f"ls -l {shlex.quote(project_root)}/.git/seeddesk/mutator-chats",
    )
    require(
        given_up,
        f"chat {chat_id} never recorded the message it sent, so nothing ever spent its opening",
        "accept and record a sent opening, which is what retires its prepared messages",
        "journalctl -t seeddesk -o cat | grep -e mutator_chat_prepared -e mutator_chat_turn",
    )
    require(
        wait_for_guest_path(guest, worktree, present=True, seconds=30.0)
        and wait_for_guest_path(
            guest,
            workspace_materialized_sidecar_path(identity, project_root),
            present=True,
            seconds=ACTION_OUTCOME_TIMEOUT,
        ),
        f"chat {chat_id} sent its opening without materializing its recorded workspace",
        "create and fence the deferred branch and worktree before starting its provider",
        f"ls -ld {worktree}; git worktree list; journalctl -t seeddesk -o cat",
    )
    # The send diagnostic precedes materialization and host startup; re-read the full journal after
    # both waits so callers can identify the host that actually received the opening.
    return guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout


def press_first_chat_message(
    guest: Guest,
    journal: str,
    chat_id: int,
    text: str,
    *,
    project_root: str = "/home/seedtest/SeedDesk",
) -> str:
    """Waits for both Enters and provider startup only; durable records, worktree materialization,
    and pricing are verified by
    `a_first_codex_turn_materializes_the_chat_streams_its_answer_and_prices_it` (use
    `send_first_chat_message` where no hosted test covers them).
    """
    identity = chat_identity(journal, chat_id, Path(project_root).name)
    type_terminal_command(guest, text)
    journal = await_mutator_diagnostic(
        guest,
        journal,
        lambda log: f"mutator_chat_prepared chat={identity} messages=1 " in log,
        f"Enter in chat {chat_id} prepared no message",
        "prepare the message written into a chat that has not spoken",
    )
    press_key(guest, "ret")
    return await_mutator_diagnostic(
        guest,
        journal,
        lambda log: f"mutator_chat_prepared_sent chat={identity} messages=1" in log
        and f"mutator_agent_process_started chat={identity} " in log,
        f"the empty Enter in chat {chat_id} did not start the chat with its opening",
        "send everything a chat has prepared on the Enter that finds its field empty",
    )


def await_widget_picker_scanout(guest: Guest, before: Path) -> None:
    from .desktop_shell_input_experiments import _scanout_output
    from .frame_observation import OutputFrameObserver
    from .interactive import _semantic_navigator
    from .operation import Deadline, current_deadline, operation_scope
    from .visual import ppm_image

    deadline = current_deadline() or Deadline.after(ACTION_OUTCOME_TIMEOUT)
    with operation_scope(deadline, guest=guest):
        # The hierarchy diagnostic is emitted inside the generation, before
        # its response reaches the broker. A subsequent inventory round trip
        # passes that response and adopts its scene before answering us.
        inventory = _semantic_navigator(guest).snapshot(deadline)
        width, height, _pixels = ppm_image(before)
        output = _scanout_output(guest.observe_desktop(), (width, height))
        observer = OutputFrameObserver(guest, output["name"])
        observer.await_current_scene(session=inventory["session_id"], deadline=deadline)


def verify_widget_picker_scanout(
    guest: Guest, journal: str
) -> str:
    """Broker query, click handling, and sandboxed provider expansion run in headless/hosted tests;
    this smoke only proves picker feedback renders on a real scanned-out screen.
    """
    type_text(guest, "Make this button greener:")
    # Capture the caret box and prove the typed text rendered while unveiled, because Point mode's
    # veil darkens the caret out of its identifying color across later modal frame comparisons.
    before, draft_caret = settle_caret(guest, "mutator-widget-pointer-before")
    require(
        draft_caret is not None,
        "the widget-pointer draft never reached a stable visible caret",
        "finish drawing the typed draft before starting the modal widget picker",
        f"open {before}",
    )
    assert draft_caret is not None

    def picker_scene_changed(first: Path, second: Path) -> bool:
        return frames_differ_beyond_the_caret_and_clock(
            first, second, known_caret=draft_caret
        )

    point = (
        mutator_window_width(journal) - MUTATOR_POINT_CENTER_FROM_RIGHT,
        MUTATOR_POINT_CENTER_Y,
    )
    starts = journal.count("mutator_widget_pick_started")
    answers = journal.count(WIDGET_PICK_ANSWERED)
    # The desktop holds this press back from every client, so other programs'
    # menus survive it to be pointed at; the Mutator learns of it through its
    # press trigger rather than as a click.
    journal = click_mutator_position_with_relative_traversal(
        guest, point, "Some(PointAtWidget)", trigger_diagnostic=POINT_TRIGGER_PRESSED
    )
    journal = await_mutator_diagnostic(
        guest,
        journal,
        lambda log: log.count("mutator_widget_pick_started") > starts,
        "the Point at button did not start a desktop widget pick",
        "bind the Mutator's inspector manager and route the header control into a pick",
    )
    # Point mode draws an initial 2-level guess immediately until the target window replies a
    # Wayland round trip later, replacing the hierarchy and resetting selection to deepest level.
    # Wait for `WIDGET_PICK_ANSWERED` before walking so a late hierarchy replacement does not look
    # like a keystroke caption change.
    journal = await_mutator_diagnostic(
        guest,
        journal,
        lambda log: log.count(WIDGET_PICK_ANSWERED) > answers,
        "the pointed window never answered the pick with its own widget hierarchy",
        "answer the inspector query from the pointed surface and put it under the pick",
    )
    answered = journal.count(WIDGET_PICK_ANSWERED)
    await_widget_picker_scanout(guest, before)

    # Kernel key ack does not prove the separate generation process has drawn and presented the
    # Wayland round-trip update; the scanout fence above ensures captions are not both the initial
    # 2/2 guess.
    agreeing: list[Path] = []

    def caption_settled(frame: Path) -> bool:
        if not picker_scene_changed(before, frame):
            return False
        if widget_picker_caption(frame) is None:
            agreeing.clear()
            return False
        if agreeing and not widget_picker_selection_changed(agreeing[-1], frame):
            return True
        agreeing.append(frame)
        return False

    pointed = settle_frame(guest, "mutator-widget-pointer-pointed", caption_settled)
    require(
        picker_scene_changed(before, pointed),
        "Point mode drew no visible crosshair, veil, region, or caption",
        "render the selected widget region in the generation's modal scene",
        f"open {before} and {pointed}",
    )
    # Compare only the picker caption, not the whole screen: background chrome under the veil (such
    # as Merge Manager sidebar phase polls) keeps redrawing and causes both false positives and
    # false vetoes.
    require(
        widget_picker_caption(pointed) is not None,
        "Point mode drew no caption naming what it had selected",
        "draw the picker's caption panel over the veil while a widget is selected",
        f"open {pointed}",
    )
    press_key(guest, "up")
    parent = settle_frame(
        guest,
        "mutator-widget-pointer-parent",
        lambda frame: widget_picker_selection_changed(pointed, frame),
    )
    require(
        widget_picker_selection_changed(pointed, parent),
        "walking up the pointed widget hierarchy changed no visual feedback",
        "select the parent region on Up and redraw the veil, region, and caption",
        f"open {pointed} and {parent}",
    )
    press_key(guest, "down")
    restored = settle_frame(
        guest,
        "mutator-widget-pointer-restored",
        lambda frame: not widget_picker_selection_changed(pointed, frame),
    )
    # Assert no new `WIDGET_PICK_ANSWERED` occurred during the Up/Down walk: a mid-walk hierarchy
    # replacement resets selection to deepest level and stalls frame-only comparison for 30 silent
    # seconds.
    walked = journal_snapshot(guest).count(WIDGET_PICK_ANSWERED) - answered
    require(
        walked == 0,
        "the pointed hierarchy was replaced during its Up/Down scanout walk",
        "retain the answered hierarchy until its confirming release instead of accepting replacement pixels",
        "journalctl -t seeddesk -o cat",
    )
    require(
        not widget_picker_selection_changed(pointed, restored),
        "walking back down the pointed widget hierarchy did not restore the target",
        "select the child region on Down and redraw the veil, region, and caption",
        f"open {pointed} and {restored}; the window answered the pick"
        f" {walked} more times during the walk",
    )

    attachments = journal.count("mutator_widget_pointer_attached")
    click_left(guest)
    journal = await_mutator_diagnostic(
        guest,
        journal,
        lambda log: log.count("mutator_widget_pointer_attached") > attachments,
        "the confirming Point-mode click attached no widget hierarchy",
        "complete the broker-owned pick on release and deliver it to the requesting client",
    )
    # Attachment is positive release/consumer progress. Only after that may a
    # caption-free frame prove that this completed pick left the display.
    settle_frame(
        guest,
        "mutator-widget-pointer-finished",
        lambda frame: widget_picker_caption(frame) is None,
    )
    # The native checks submit the selected hierarchy to a real provider.
    # Retire this scanout fixture's draft before the next controller request.
    press_key(guest, "ctrl-a")
    press_key(guest, "backspace")
    return journal


def chat_worktree(
    journal: str, chat_id: int, worktree_repository: str | None = None
) -> str:
    worktree_scope = (
        rf"(?=[^\n]*worktree=[^ \n]*/{re.escape(worktree_repository)}/"
        rf"chat-{chat_id}-[0-9a-f]{{32}}(?: |$))"
        if worktree_repository is not None
        else ""
    )
    worktrees = re.findall(
        rf"mutator_chat_created(?:_deferred)? chat={chat_id} "
        rf"{worktree_scope}[^\n]*worktree=(\S+)",
        journal,
    )
    require(
        len(worktrees) == 1,
        f"chat {chat_id} did not announce exactly one private worktree",
        "keep the mutator_chat_created diagnostic naming the chat's worktree",
        "journalctl -t seeddesk -o cat",
    )
    return worktrees[0]


def verify_the_worktree_path_opens_seeddesk_file_explorer(
    guest: Guest, journal: str, *, retain_processes
) -> str:
    from .application_operations import ApplicationObserver
    from .causal_wait import await_condition
    from .mutator_process import capture_process_forest, wait_for_process_births_gone
    from .operation import current_deadline
    from .xwayland import verify_nemo_is_absent

    deadline = current_deadline()
    if deadline is None:
        raise RuntimeError("the worktree Explorer requires its scenario deadline")
    verify_nemo_is_absent(guest)
    worktree = chat_worktree(journal, 1)
    observer = ApplicationObserver(guest)
    baseline = observer.read(deadline)
    excluded = frozenset(launch["serial"] for launch in baseline["launches"])
    before = journal_snapshot(guest)
    opened_event = f"mutator_worktree_opened path={worktree}"
    identities = re.findall(
        r"mutator_chat_created(?:_deferred)? chat=1 identity=([0-9a-f]{32})(?: |$)",
        journal,
    )
    require(identities, "chat 1 did not name its worktree-link identity",
            "retain the created chat's identity diagnostic", "journalctl -t seeddesk -o cat")
    pattern = (rf"mutator_worktree_link chat={identities[-1]} "
               r"rect=(-?\d+),(-?\d+),(\d+),(\d+)")
    journal, _ = wait_for_journal(
        guest, before, lambda log: bool(re.findall(pattern, log)), deadline.remaining,
    )
    rectangles = re.findall(pattern, journal)
    require(rectangles, "the Mutator did not publish its worktree-link rectangle",
            "publish the live OpenWorktree hit geometry when it changes",
            "journalctl -t seeddesk -o cat")
    x, y, width, height = map(int, rectangles[-1])
    journal = click_mutator_position(
        guest, (x + width // 2, y + height // 2), "Some(OpenWorktree)",
    )
    journal, opened = wait_for_journal(
        guest, journal, lambda log: log.count(opened_event) > before.count(opened_event),
        deadline.remaining,
    )
    require(opened, "the Mutator did not finish its worktree-opening request",
            "resolve the authenticated directory request through the active app catalog",
            "journalctl -t seeddesk -o cat")

    def newly_mapped():
        candidates = observer.candidates(observer.read(deadline), "file-explorer", excluding=excluded)
        return candidates[0] if candidates else None

    # The launch is its window; the keyboard is given below, before Alt+F4.
    # A launch at Mutator's request gets the keyboard only if its window
    # arrives within FOREGROUND_LAUNCH_MICROS (foreground.rs).
    explorer = await_condition(
        newly_mapped,
        lambda instance: (instance is not None
                          and instance.process is not None and instance.client_process is not None),
        boundary="the worktree's new canonical File Explorer launch and client",
        seconds=deadline.remaining,
    )
    retain_processes((explorer.process, explorer.client_process))
    processes, _ = capture_process_forest(
        guest, (explorer.process, explorer.client_process), deadline=deadline,
    )
    retain_processes(processes)
    read_arguments = (
        "import json,pathlib,sys; "
        "raw=pathlib.Path(f'/proc/{sys.argv[1]}/cmdline').read_bytes(); "
        "print(json.dumps([part.decode() for part in raw.rstrip(b'\\0').split(b'\\0')]))"
    )
    # The canonical peer's birth brackets the proc read. A reused PID cannot
    # supply a different executable's otherwise matching positional argument.
    with explorer.client_scope(guest):
        argument_result = guest.ssh(
            f"python3 -c {shlex.quote(read_arguments)} {explorer.client_process.pid}", check=False,
        )
    try:
        arguments = json.loads(argument_result.stdout)
    except json.JSONDecodeError:
        arguments = None
    require(
        argument_result.returncode == 0 and isinstance(arguments, list)
        and arguments[1:] == [worktree],
        f"File Explorer did not receive exactly the chat worktree: {arguments!r}",
        "preserve the worktree path as the catalog app's one optional launch parameter",
        "journalctl -t seeddesk -o cat",
    )
    focus_owned_window(guest, explorer, deadline=deadline)
    current = observer.refresh(explorer, deadline)
    require(current is not None and current.focused,
            "the worktree Explorer lost its canonical keyboard focus before close",
            "keep the opened Explorer focused until its one ordinary close request",
            "journalctl -t seeddesk -o cat")
    press_key(guest, "alt-f4")
    await_condition(lambda: observer.refresh(explorer, deadline), lambda value: value is None,
                    boundary="the exact worktree Explorer window retiring",
                    seconds=deadline.remaining)
    require(wait_for_process_births_gone(guest, processes, deadline=deadline),
            "the worktree Explorer unmapped but its original process tree did not retire",
            "finish the ordinary client close and reap the catalog launch",
            "ps -ef --forest; journalctl -t seeddesk -o cat")
    return journal_snapshot(guest)


def verify_all_backends_reach_one_declared_tool_bridge(
    guest: Guest, backends: tuple[str, ...] = ("codex", "claude")
) -> None:
    """Verifies the full live path (provider, proxy, portal, lease) rather than CLI flags
    (`--strict-mcp-config`, `-c mcp_servers...`, ACP `mcpServers`) by having each double actually
    start and speak MCP to the installed Mutator binary.
    """

    from .mutator_process import chat_agent_pid

    recordings = {}
    recording_paths = {}
    for backend in backends:
        provider = chat_agent_pid(guest, backend)
        require(provider.isdigit(), f"the {backend} chat has no live provider",
                "keep the exact provider running while reading its MCP evidence",
                "journalctl -t seeddesk -o cat")
        state = f".{backend}"
        path = f"/proc/{provider}/root/home/seedtest/{state}/seeddesk-fake-mcp.json"
        recording_paths[backend] = path
        read = guest.ssh(f"cat {path}", check=False)
        require(
            read.returncode == 0,
            f"the {backend} double recorded nothing about the MCP server SeedDesk "
            "declared to it",
            "declare exactly one MCP server to every chat, for every backend",
            f"cat {path}",
        )
        recordings[backend] = json.loads(read.stdout)

    for backend, recorded in recordings.items():
        require(
            "error" not in recorded,
            f"the {backend} double could not reach the server SeedDesk declared: "
            f"{recorded.get('error')}",
            "declare one reachable stdio MCP server per chat",
            f"cat {recording_paths[backend]}",
        )
        require(
            recorded.get("name") == "seeddesk_vm"
            and len(recorded.get("declared", {}).get("servers", {})) == 1,
            f"the {backend} double was declared {recorded.get('declared')}, not exactly "
            "SeedDesk's one server",
            "declare SeedDesk's one server and nothing the account carries",
            f"cat {recording_paths[backend]}",
        )

    codex_tools = recordings["codex"]["probe"]["tools"]
    codex_schemas = recordings["codex"]["probe"]["schemas"]
    for backend in (name for name in backends if name != "codex"):
        require(
            codex_tools == recordings[backend]["probe"]["tools"],
            f"Codex and {backend} reach different tools: {codex_tools} against "
            f"{recordings[backend]['probe']['tools']}",
            "expose one bounded tool contract to every backend",
            "diff the recorded MCP probes",
        )
        require(
            codex_schemas == recordings[backend]["probe"]["schemas"],
            f"Codex and {backend} reach the same tool names with different schemas",
            "expose one bounded tool contract to every backend",
            "diff the recorded MCP probes",
        )
    for required in (
        "prepare_mutator_chat",
        "vm_status",
        "vm_boot_current",
        "vm_boot_revision",
        "start_interaction_capture",
        "finish_interaction_capture",
        "cancel_interaction_capture",
        "run_experiment",
        "export_experiment",
        "compare_experiments",
        "vm_pause",
        "vm_reprovision",
        "vm_wait",
        "vm_wait_for_call",
        "vm_cancel_call",
        "vm_restart_guest",
        "restart_seeddesk",
        "snapshot",
        "wait_and_snapshot",
        "capture_frames",
        "capture_audio",
        "start_screen_recording",
        "finish_screen_recording",
        "move_mouse",
        "move_mouse_by",
        "click",
        "touch",
        "touchpad_gesture",
        "type_text",
        "press_key",
        "key_chord",
        "keyboard_sequence",
        "pointer_button",
        "scroll",
        "clipboard_write",
        "clipboard_read",
        "fixture_upload",
        "fixture_download",
        "guest_exec",
        "guest_diagnostics",
        "launch_app",
        "observe_windows",
        "inventory_ui",
        "inspect_ui_at",
        "wait_for_ui",
        "click_ui",
        "wait_for_observation",
        "close_app",
        "measure_fps",
    ):
        require(
            required in codex_tools,
            f"the declared VM tools omit {required}: {codex_tools}",
            "declare the whole bounded VM tool contract",
            "read the recorded MCP probe",
        )
    for forbidden in ("start_vm", "stop_vm", "grant_vm", "revoke_vm"):
        require(
            forbidden not in codex_tools,
            f"a provider can reach {forbidden}, so a VM is not a person's decision",
            "let lifecycle tools replace guests only beneath the person's existing grant",
            "read the recorded MCP probe",
        )

    called = recordings["codex"]["probe"]["call"]
    require(
        called["tool"] == "vm_status" and not called["is_error"],
        "vm_status refused to answer a chat that has no VM, leaving an agent guessing",
        "answer vm_status whatever the lease is doing",
        "read the recorded MCP probe",
    )
    require(
        (called.get("structured") or {}).get("phase") == "off",
        f"a chat nobody granted a VM reports phase {called.get('structured')}",
        "report no VM until a person has granted one",
        "read the recorded MCP probe",
    )
