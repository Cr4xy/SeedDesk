from __future__ import annotations

import json
from pathlib import Path

from . import account_locations as locations

# Original's shell and Mutator as the theme writes them
# (`crates/seeddesk-appearance/src/appearance/theme`): every colour and distance below
# that mirrors one of their roles is read from here rather than restated, and
# `the_vm_harness_reads_original_exactly_as_the_theme_writes_it` holds this
# file to the theme, so a deliberate edit of Original reaches these checks.
# fixture-dependency: tests/vm/vm_acceptance/original_theme.json
_ORIGINAL = json.loads(
    Path(__file__).with_name("original_theme.json").read_text(encoding="utf-8")
)


def _original(family: str, part: str, role: str):

    value = _ORIGINAL[family][part]
    for key in role.split("."):
        value = value[key]
    return value


def _colour(family: str, role: str) -> tuple[int, int, int]:

    written = _original(family, "palette", role)
    return tuple(int(written[at : at + 2], 16) for at in (1, 3, 5))


def _opacity(family: str, role: str) -> int:

    written = _original(family, "palette", role)
    return int(written[7:9], 16) if len(written) == 9 else 255


# The command is the only text in the Mutator drawn in this exact color.
PROVIDER_ACTIVITY_COMMAND_COLOR = _colour("mutator", "transcript.provider_activity_command")
# Provider Show/Hide uses the prepared-action fill but has its own compact
# dimensions, which distinguish it from every other control using that fill.
PROVIDER_ACTIVITY_TOGGLE_COLOR = _colour("mutator", "transcript.small_control")
PROVIDER_ACTIVITY_TOGGLE_WIDTH = 54
PROVIDER_ACTIVITY_TOGGLE_HEIGHT = 22
# Stop button (88x34) exceeds 2,000 px of HEADER_STOP_COLOR while active; window-close hover shares
# this color but is too small to reach the bound.
MUTATOR_AGENT_STOP_COLOR = _colour("mutator", "header.stop")
MUTATOR_AGENT_STOP_MIN_PIXELS = 2_000
MUTATOR_AGENT_BUBBLE_COLOR = _colour("mutator", "transcript.answer_bubble")
MUTATOR_USER_BUBBLE_COLOR = _colour("mutator", "transcript.user_bubble")
# The message-field caret, mirrored from render_conversation. Conversation
# marks and the thinking indicator use the same accent colour, so its exact
# narrow filled rectangle — not colour alone — identifies it on a screendump.
MUTATOR_CARET_COLOR = _colour("mutator", "field.caret")
MUTATOR_CARET_WIDTH = 2
MUTATOR_CARET_HEIGHT = 24
# The compact New App editors deliberately use the ordinary text color and
# their one-line height for a caret, rather than the conversation field's
# accent and taller line. Both are exact renderer-owned rectangles.
MUTATOR_NEW_APP_CARET_COLOR = _colour("mutator", "dialogs.field_caret")
MUTATOR_NEW_APP_CARET_WIDTH = 2
MUTATOR_NEW_APP_CARET_HEIGHT = 18
# The band every swept selection is painted in, mirrored from SELECTION_COLOR.
# Nothing else the Mutator draws carries it, so its pixels on a whole
# screendump are the selection standing there and nothing besides.
MUTATOR_SELECTION_COLOR = _colour("mutator", "window.selection")
# Private host socket leaves encode all 128 random bits in unpadded URL-safe
# base64 so ordinary checkout paths fit AF_UNIX.
CHAT_HOST_SOCKET_TOKEN_PATTERN = r"[A-Za-z0-9_-]{22}"
CHAT_HOST_EPOCH_PATTERN = (
    r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}"
)
CHAT_HOST_NONCE_PATTERN = r"[0-9a-f]{32}"
# Mirrored from USAGE_SPENT_COLOR; unique across the Mutator window so whole-screendump pixel
# matches isolate the usage meter.
USAGE_SPENT_COLOR = _colour("mutator", "sidebar.usage_spent")
# The desktop grid's folder front, mirrored from FOLDER_FRONT_RGBA. The Menu
# button's sprout wears the same green and stands inside the bar strip, so a
# scan for it above the bar finds folders on the desktop and nothing else.
DESKTOP_FOLDER_COLOR = _colour("shell", "seed")
# The generation's bottom bar height, mirrored from BAR_HEIGHT. The bar's
# wall clock repaints that strip every second, so frame comparisons that ask
# "did anything render?" must leave the strip out.
MENU_BAR_HEIGHT = _original("shell", "spacing", "bar_height")
# Mirrored from the shell generation so public portal checks can verify capture-consent curtains and
# active-sharing indicators without private state hooks.
PORTAL_INDICATOR_COLOR = _colour("shell", "status.sharing")
PORTAL_PICKER_PANEL_MAX_WIDTH = 620
PORTAL_PICKER_PANEL_MAX_HEIGHT = 600
PORTAL_PICKER_INSET = 12
PORTAL_PICKER_PADDING = 14
PORTAL_PICKER_HEADER = 106
PORTAL_PICKER_CARD_HEIGHT = 62
PORTAL_PICKER_CARD_GAP = 7
PORTAL_PICKER_BUTTON_HEIGHT = 30
PORTAL_INDICATOR_HEIGHT = 28
PORTAL_INDICATOR_GAP = 3
PORTAL_INDICATOR_STOP_WIDTH = 58
# Mirrored from TITLE_BAR_HEIGHT, TITLE_BAR_RGBA, and TITLE_BUTTON_WIDTH; top rows stop short of
# centered marks so they hold only the bar shade.
WINDOW_TITLE_BAR_HEIGHT = _original("shell", "spacing", "title_bar_height")
# X11 xlogo sizes its window pre-map via -geometry in server pixels; 320x240 divides evenly by every
# whole-number X scale without rounding.
X_GEOMETRY_PROGRAM = "/usr/bin/xlogo"
X_GEOMETRY_WIDTH = 320
X_GEOMETRY_HEIGHT = 240
# Marker file keeps the desktop-action test isolated to action dispatch rather than a second X11
# window (Terminal=true is tested separately).
DESKTOP_ACTION_MARKER = "/home/seedtest/seeddeskdesktopaction"
# System applications directory entry for menu-launch tests; the menu watches and re-reads this
# directory on change.
MENU_SIZE_ENTRY_PATH = "/usr/share/applications/seeddesk-boxcheck.desktop"
TERMINAL_COMMAND_ENTRY_PATH = (
    "/usr/share/applications/seeddesk-terminal-command-probe.desktop"
)
TERMINAL_COMMAND_PROBE = "/home/seedtest/seeddesk-terminal-command-probe"
TERMINAL_COMMAND_RESULT = "/home/seedtest/seeddesk-terminal-command-argv.json"
POPUP_PROBE_ENTRY_PATH = "/usr/share/applications/seeddesk-popup-probe.desktop"
POPUP_PROBE_STATE_DIRECTORY = "/tmp/seeddesk-popup-probe"
# The marker that fixture answers its submenu through, inside the private
# `/tmp` a desktop launch gets. `SUBMENU_MARKER` in `tests/vm/cursor_probe.rs`.
POPUP_PROBE_SUBMENU_REPORT = "submenu"
SHUTDOWN_PROBE_ENTRY_PATH = "/usr/share/applications/seeddesk-shutdown-probe.desktop"
SHUTDOWN_PROBE_STATE = "/home/seedtest/.seeddesk-shutdown-probe"
SHUTDOWN_PROBE_ENTRY = (
    "[Desktop Entry]\n"
    "Type=Application\n"
    "Name=Shutdown Probe\n"
    f"Exec=/opt/seeddesk/seeddesk-shutdown-probe --state-directory {SHUTDOWN_PROBE_STATE}\n"
    "Terminal=false\n"
    "Categories=Utility;\n"
    "StartupWMClass=org.seeddesk.ShutdownProbe\n"
)
# Mirrored from menu_footer_buttons at 100% scale as px offsets left of the Start panel's 540px
# right edge, exercising real pointer clicks instead of hooks.
SESSION_FOOTER_RIGHT_OFFSETS = {
    "Log out": 254,
    "Restart": 173,
    "Shut down": 70,
}
# Disposable guests shim only the two machine-facing systemctl verbs to log here; all other
# systemctl ops forward to the real binary.
SESSION_DIRECTIVE_LOG = "/run/seeddesk-vm-session-directives"
# `/run` is mounted noexec in the provisioned guest. Keep both executable
# halves on the guest's ordinary executable root filesystem; the bind-mounted
# file otherwise inherits `/run`'s noexec policy at `/usr/bin/systemctl`.
SESSION_SYSTEMCTL_REAL = "/opt/seeddesk/seeddesk-vm-systemctl-real"
SESSION_SYSTEMCTL_SHIM = "/opt/seeddesk/seeddesk-vm-systemctl-shim"
WINDOW_TITLE_BAR_COLOR = _colour("shell", "panel")
WINDOW_TITLE_BUTTON_WIDTH = _original("shell", "spacing", "title_button_width")
WINDOW_TITLE_BAR_CLEAR_ROWS = (1, 5)
# Mirrored from seed_icon_rect, FLOAT_LIFT, and FLOAT_BOB (cols 12-28 + 3px lift); excludes col <=11
# and bottom 6 rows where the corner-clamped cursor sits, plus the right label.
MENU_MARK_COLUMNS = (11, 32)
MENU_MARK_CURSOR_ROWS = 6
# Mirrored from BAR_RGBA; unique on a windowless desktop so pixel counts measure how many scanout
# rows one logical bar height spans under render scaling.
MENU_BAR_COLOR = _colour("shell", "bar")
# The menu panel's own fill, mirrored from MENU_RGBA. It is the one tone the
# shell tints toward green, so counting these pixels says whether a menu is
# standing however much else the desktop is showing.
MENU_PANEL_COLOR = _colour("shell", "menu")
# The row a keyboard-driven context menu is standing on, mirrored from
# MENU_HOVER_RGBA. Waiting for this solid fill orders a following Enter behind
# the arrow presses on a loaded guest instead of assuming scanout caught up.
MENU_ROW_SELECTED_COLOR = _colour("shell", "menu_hover")
MENU_ROW_SELECTED_PIXELS = 1000
MENU_PANEL_ABSENT = 500
MENU_PANEL_DRAWN = 2000
# Empty search recovers panel fill vs full list; 1200 sits below a short-list swing (~2000 px incl.
# status line) yet above search-field caret/typing deltas.
MENU_LIST_PIXELS = 1200
# Mirrored from DesktopAppearance::default; black alpha drop shadows only darken this flat gray,
# distinguishing window decorations from client shadows.
DESKTOP_BACKGROUND_COLOR = _colour("shell", "desktop_background")
# How far outside its rectangle a window's frame is looked for, and how far
# from that rectangle the frame may stand. No client's shadow reaches further
# than the first; the second is the antialiased edge of the frame itself.
WINDOW_FRAME_SEARCH = 60
WINDOW_FRAME_TOLERANCE = 3
# How far below its own top edge a client's title bar is sampled across: past
# the rounded corners every client-side decoration draws there, and well
# inside a title bar's height.
WINDOW_TITLE_BAR_PROBE = 12
# How far below its top edge the terminal's title bar is pressed. This row is
# inside SeedTerm's broker-drawn bar with room to spare on either side of the
# pointer steering's tolerance.
TERMINAL_TITLE_BAR_ROW = 20
SEEDTERM_APPLICATION_ID = "seedterm"
# Path-anchored first-arg match for the active registry's app-seedterm binary; avoids .* crossing
# wrapper args in session-bus holder or broker runuser.
SEEDTERM_PROCESS_PATTERN = r"^/[^ ]*/app-seedterm( |$)"
# Mirrored from graphics_arguments for the second pinned virtio GPU; QEMU screendump selects a
# display device and defaults to the first output.
SECOND_DISPLAY_DEVICE = "display1"
# How far inside a display's right edge a carried window is taken. It is clear
# of the WINDOW_SNAP_EDGE band the shell offers a half of the screen in, so
# what the window does there is what the pointer did with it and nothing else.
WINDOW_CARRY_EDGE_GAP = 48
# Carry starts only after the client toolkit's drag threshold plus pointer-steering tolerance,
# offsetting the grabbed window by up to 16 px.
WINDOW_CARRY_GRAB_TOLERANCE = 16
# How far off the rectangle it was carried from a window may come back: the
# same offset the carry was taken with, plus what the steering back and the
# antialiased edge of the measured frame are each worth.
WINDOW_CARRY_RETURN_TOLERANCE = 24
# Blind-step steering tracks last direction when a client hides/replaces the cursor over a large
# surface (e.g. terminal); 40 frames caps recovery before failing.
POINTER_STEERING_STEPS = 40
# USB HID packets always move the pointer once accepted, so motionless steps indicate dropped/wedged
# packets (observed 3.2s stall vs 0.28s step); 8 allows drain backoff.
POINTER_STALLED_STEPS = 8
# Initial drain delay after a swallowed USB HID step; grows linearly per consecutive stall in a walk
# while normal walks pay zero.
POINTER_STALL_QUIET = 0.5
# Raw pointer step size may be sub-pixel under scaling, so only >=3 units with zero screen movement
# accuses the emulated mouse of stalling.
POINTER_STALL_MINIMUM_STEP = 3
# Must exceed the service's 30s watchdog plus bounded exit-hook VT restore time under loaded-host
# conditions.
FAULT_VT_RETURN_TIMEOUT = 45
# Compositor copies/fsyncs/verifies the whole bundle (budget: 22s = MAX_GENERATION_SNAPSHOT_DURATION
# + MAX_RELOAD_TRANSACTION_DURATION; 0.5s idle, 9.6s under disk contention); 30s avoids false
# shortcut-drop failures.
GENERATION_RELOAD_TIMEOUT = 30
# Loaded-host budget (measured >4.7s journald publish lag and 2-vCPU scheduling delays); never use
# for negative windows where an event must not occur.
ACTION_OUTCOME_TIMEOUT = 30.0
# QEMU's USB mouse exposes current state without a click queue; polling guest evdev for down before
# release (and up before next press) prevents coalesced/dropped clicks and false missing-wl_pointer
# failures.
GUEST_BUTTON_PROBE = """
import fcntl
import glob
import sys
import time

button = int(sys.argv[2], 0)
expected = sys.argv[3]
if expected not in ("held", "released"):
    sys.exit(3)
KEY_BYTES = 96
EVIOCGBIT_KEY = 0x80604521
EVIOCGKEY = 0x80604518

devices = []
for path in glob.glob("/dev/input/event*"):
    device = None
    try:
        device = open(path, "rb", buffering=0)
        capabilities = bytearray(KEY_BYTES)
        fcntl.ioctl(device, EVIOCGBIT_KEY, capabilities, True)
    except OSError:
        if device is not None:
            device.close()
        continue
    if capabilities[button // 8] & (1 << (button % 8)):
        devices.append(device)
    else:
        device.close()

if not devices:
    sys.exit(2)

deadline = time.monotonic() + float(sys.argv[1])
while True:
    held = False
    for device in devices:
        keys = bytearray(KEY_BYTES)
        fcntl.ioctl(device, EVIOCGKEY, keys, True)
        if keys[button // 8] & (1 << (button % 8)):
            held = True
            break
    if held == (expected == "held"):
        sys.exit(0)
    if time.monotonic() >= deadline:
        sys.exit(1)
    time.sleep(0.01)
""".strip()
DESKTOP_STATE_PATH = locations.resolve("DESKTOP_STATE_PATH")
DESKTOP_STORE_SCHEMA = 2
TRUSTED_CONTROLLER_PATH = locations.resolve("TRUSTED_CONTROLLER_PATH")
# The shell text color, mirrored from TEXT_RGBA: fully covered clock and
# label pixels scan out in exactly this gray.
SHELL_TEXT_COLOR = _colour("shell", "text")
# The surfaces every app built on the shared controls fills its window with,
# as Original writes them: File Explorer's dialog shows them across most of
# its window, and the shell's settling veil over a dialog that has not yet
# taken input leaves not one pixel of either.
# fixture-dependency: crates/seeddesk-appearance/themes/original.json
_ORIGINAL_WIDGETS = json.loads(
    (Path(__file__).resolve().parents[3] / "crates/seeddesk-appearance/themes/original.json")
    .read_text(encoding="utf-8")
)["palette"]["widgets"]
APP_SURFACE_COLORS = tuple(
    tuple(int(_ORIGINAL_WIDGETS[role][at : at + 2], 16) for at in (1, 3, 5))
    for role in ("shared_background", "shared_chrome")
)
# The lock screen's sheet, mirrored from CURTAIN_RGBA. It is darker than the
# desktop's own background and covers every output whole, so counting it says
# whether the session is shut.
LOCK_CURTAIN_COLOR = _colour("shell", "curtain")
# The color the lock screen answers a refused passphrase in, mirrored from
# LOCK_REFUSED_RGBA. Nothing else the shell draws wears it.
LOCK_REFUSED_COLOR = _colour("shell", "status.error")
# The file a command typed at the lock screen would create if its keystrokes
# reached the focused terminal.
LOCK_INTRUDER_MARKER_NAME = "seeddesklocked"
LOCK_INTRUDER_MARKER = f"/home/seedtest/{LOCK_INTRUDER_MARKER_NAME}"
# How few fully covered text pixels a drawn lock prompt cannot have. Its clock
# alone is drawn at 72 logical pixels, so a prompt that is really on the screen
# carries thousands and one that is missing carries none.
LOCK_PROMPT_TEXT_PIXELS = 500
# How long the broker makes the attempt after one refusal wait, mirrored from
# session_authentication_cooldown, with room for the round trip around it.
LOCK_COOLDOWN_SECONDS = 2.0
# Mirrored from CURSOR_OUTLINE_RGBA; unique on a windowless desktop with dozens of fully covered px,
# detecting which output holds the pointer.
BROKER_CURSOR_COLOR = _colour("shell", "pointer_outline")
# Mirrored from SEED_RGBA (solid, unblended); scanning outside the bar strip avoids the Menu sprout
# and isolates the snip rectangle.
SNIP_OUTLINE_COLOR = _colour("shell", "seed")
# Mirrored from RECORDING_RGBA, RECORDING_FRAME_THICKNESS, and RECORDING_FRAME_GAP (solid, unique);
# gap=1 sits outside the captured rect so the broker does not record its own frame.
RECORDING_COLOR = _colour("shell", "status.recording")
SHUTDOWN_PROBE_PROMPT_COLOR = (198, 84, 36)
SHUTDOWN_PANEL_COLOR = _colour("shell", "panel")
# The PolicyKit prompt shares the shell's modal panel paint, but its fixed
# 700-by-430 body leaves well over this many untouched panel pixels after its
# text, field, buttons, and border have been composed.
POLKIT_PANEL_COLOR = _colour("shell", "panel")
POLKIT_PANEL_DRAWN = 100_000
# The face its two buttons rest in once their arrival shade is gone, mirrored
# from BUTTON_HOVER_RGBA.
POLKIT_BUTTON_COLOR = _colour("shell", "button_hover")
RECORDING_FRAME_THICKNESS = 3
RECORDING_FRAME_GAP = 1
# Mirrored from FOCUS_BORDER_RGBA and FOCUS_BORDER_WIDTH (solid, unblended); intentionally distinct
# green from the Menu sprout.
FOCUS_BORDER_COLOR = _colour("shell", "focus_border")
FOCUS_BORDER_WIDTH = _original("shell", "shape", "focus_ring")
# Mirrored from WIDGET_PICK_CAPTION_EDGE_RGBA; picker veil dims other pixels (incl. focus rings),
# and max height 48 distinguishes the single-line caption from an unveiled focus ring.
WIDGET_PICK_CAPTION_EDGE_COLOR = _colour("shell", "widget_pick_caption_edge")
WIDGET_PICK_CAPTION_MAX_HEIGHT = 48
# Mirrored from push_bar (CLOCK_MARGIN from right edge); ~54 px two-line HH:MM:SS / DD.MM.YY label
# plus antialiasing slack.
BAR_CLOCK_BOX_WIDTH = 80
# Glyph antialiasing blends SHELL_TEXT_COLOR into the bar background. Count
# clearly visible neutral pixels as clock coverage too: the bar's brightest
# neutral decoration is 70, while the pointer outline is 242 and must not be
# allowed to answer for a missing clock.
BAR_CLOCK_TEXT_MIN_CHANNEL = 100
# Fixed punctuation and 12 digits exceed 5 visible neutral pixels across every possible time/date
# reading.
BAR_CLOCK_MINIMUM_VISIBLE_PIXELS = 5
# Mirrored from bar_status (~135 px clock+FPS plus system-status group, right-aligned so tray icons
# never shift it); excluded from frame-diff checks because clock/FPS repaint every second.
BAR_READINGS_BOX_WIDTH = 280
# Bottom 100 rows of the 1280x800 full-VM display sit below the terminal and its blinking caret,
# isolating bottom-parked pointer probes from client animation.
FULL_VM_POINTER_REGION_MINIMUM_Y = 700
# A notification card, the selected history row, and the unread bar dot,
# mirrored from the generation.  Each is a solid shell-owned shade: a normal
# application never needs to cooperate with the screenshot checks below.
NOTIFICATION_CARD_COLOR = _colour("shell", "notification")
NOTIFICATION_SELECTED_COLOR = _colour("shell", "notification_selected")
NOTIFICATION_UNREAD_COLOR = _colour("shell", "status.unread")
NOTIFICATION_CENTER_COLOR = _colour("shell", "panel")
# Mirrored from FRAME_RATE_RGBA and bar_status (~66 px clock, ~45 px FPS box); exact gray is unique
# vs tray/status marks and AA text, with slack stopping before the first status button.
BAR_FRAME_RATE_COLOR = _colour("shell", "frame_rate")
# Left/right offsets clear BAR_CLOCK_BOX_WIDTH (80) because FPS gray is neutral and would satisfy
# clock detection if overlapping; guarded by
# test_bottom_region_comparison_ignores_only_the_bar_readings.
BAR_FRAME_RATE_BOX_LEFT = 175
BAR_FRAME_RATE_BOX_RIGHT = 82
# Mirrored from BUTTON_ARMED_RGBA, MENU_BUTTON_WIDTH, and WINDOW_BUTTON_GAP; starts at the window
# strip because an open Menu button shares this color.
WINDOW_FOCUSED_BUTTON_COLOR = _colour("shell", "button_armed")
# Mirrored from WINDOW_BUTTON_FOCUS_EDGE_RGBA (unique green vs sprout and window ring); 1px
# outermost border leaves interior fill 2px smaller per axis.
WINDOW_FOCUSED_BUTTON_EDGE_COLOR = _colour("shell", "window_button_focus_edge")
# The four desktop controls stand between Menu and the window strip. Their
# geometry mirrors MENU_BUTTON_WIDTH, DESKTOP_SELECTOR_GAP,
# DESKTOP_BUTTON_WIDTH, DESKTOP_BUTTON_GAP, and WINDOW_BUTTON_GAP.
DESKTOP_SELECTOR_LEFT = 102
DESKTOP_BUTTON_WIDTH = _original("shell", "spacing", "desktop_button_width")
DESKTOP_BUTTON_GAP = _original("shell", "spacing", "desktop_button_gap")
DESKTOP_BUTTON_MARGIN = _original("shell", "spacing", "desktop_button_margin")
DESKTOP_BUTTON_COLOR = _colour("shell", "desktop_button")
DESKTOP_ACTIVE_BUTTON_COLOR = WINDOW_FOCUSED_BUTTON_COLOR
BAR_WINDOW_STRIP_LEFT = 210
# Mirrored from MENU_RGBA; unique above the bar, with a 1px outer border so matching pixels span
# only the interior.
WINDOW_MENU_PANEL_COLOR = _colour("shell", "menu")
# One window menu's row model, mirrored from MENU_PADDING, MENU_ENTRY_HEIGHT,
# and MENU_SEPARATOR_HEIGHT. Rows stand top to bottom from the panel's top
# padding; a group divider takes a row's place without being one.
WINDOW_MENU_PADDING = _original("shell", "spacing", "menu_padding")
WINDOW_MENU_ROW_HEIGHT = _original("shell", "spacing", "menu_entry_height")
WINDOW_MENU_SEPARATOR_HEIGHT = _original("shell", "spacing", "menu_separator_height")
# How far a walk onto one of those rows is allowed to land from its middle. A
# row is WINDOW_MENU_ROW_HEIGHT tall, so this keeps the press well inside the
# one it aims at.
POINTER_ROW_TOLERANCE = 4
MUTATOR_MAPPED_PATTERN = r'"event":"application_mapped"[^\n]*"application_id":"mutator"'
MUTATOR_UNMAPPED_PATTERN = (
    r'"event":"application_unmapped"[^\n]*"application_id":"mutator"'
)
# Only signal that the picked window answered and replaced shell-owned levels;
# test_the_widget_pick_answer_names_the_event_the_generation_prints verifies the spelling.
WIDGET_PICK_ANSWERED = "widget_pick_hierarchy_answered"
# Point-at press trigger intercepts the click before Mutator sees it, making this log event the sole
# ack; test_the_point_trigger_names_the_event_the_mutator_prints verifies spelling.
POINT_TRIGGER_PRESSED = "mutator_point_trigger_pressed"
# Bar-menu check opens 2 Mutator windows so its chip lists 2 rows; multi-window chips open an
# aggregate menu, requiring row selection for single-window actions.
MUTATOR_WINDOW_LIST_ROWS = 2
# (rows_above, dividers_above) matching installed_mutator_window_menu_state in desktop window-menu
# tests (Close follows scratchpad, tab, window-rule, auto-start, and desktop rows).
MUTATOR_SWITCH_LIST_ROW = (5, 0)
MUTATOR_CLOSE_ROW = (19, 3)
# The isolated Boxcheck entry contributes one standard action as its first row.
DESKTOP_ACTION_ROW = (0, 0)
# Right-anchored center when no candidate action or Stop is shown; mirrored from
# HEADER_ACTION_RIGHT, HEADER_ACTION_TOP, HEADER_ACTION_HEIGHT, HEADER_CONTROL_GAP, and
# HEADER_POINT_WIDTH.
MUTATOR_POINT_CENTER_FROM_RIGHT = 71
MUTATOR_POINT_CENTER_Y = 95
# Mirrored from HEADER_TAKEOVER_WIDTH in the reserved Stop slot; both values are 290 because Stop
# availability never shifts adjacent controls.
MUTATOR_TAKEOVER_CENTER_FROM_RIGHT = 290
MUTATOR_TAKEOVER_CENTER_FROM_RIGHT_BESIDE_STOP = 290
# Mirrored from render_changed_files; shared with picker, consent, and chat-row menus, so pixel
# matching isolates the card only when none of those are open.
MUTATOR_CARD_FILL_COLOR = _colour("mutator", "card.fill")
# Mirrored from DEFAULT_SIDEBAR_WIDTH and PENDING_CONFIRMATION_COLOR; sidebar divider is draggable,
# so checks must leave it at its initial 230 px position.
MUTATOR_SIDEBAR_WIDTH = 230
MUTATOR_PENDING_CONFIRMATION_COLOR = _colour("mutator", "sidebar.pending_confirmation")
# The right edge of the column a chat row's leading indicator is drawn in —
# its status disc, its archived-workspace warning, and the exclamation an
# unanswered trusted card replaces both with. SIDEBAR_PADDING puts the widest
# of them at x=22 across 20 pixels, so this holds the whole indicator and
# nothing else the row draws.
MUTATOR_CHAT_MARKER_RIGHT = 60
# The first row the chat list occupies, mirrored from CHAT_LIST_TOP. Above it
# stand New Chat, New App, and Harness wishlist. The creation buttons carry a
# warning of their own in the very yellow the trusted-card marker uses, so a
# sweep for that marker begins here rather than at the sidebar's top edge.
MUTATOR_CHAT_LIST_TOP = 186
# (left, top, width, height) mirrored from SIDEBAR_PADDING (14), DEFAULT_SIDEBAR_WIDTH (230),
# NEW_CHAT_TOP (18), NEW_CHAT_HEIGHT (50), NEW_APP_TOP (76), and NEW_APP_HEIGHT (44) with unmoved
# divider.
MUTATOR_NEW_CHAT_BUTTON_BOX = (14, 18, 202, 50)
MUTATOR_NEW_APP_BUTTON_BOX = (14, 76, 202, 44)
# The red both buttons carry while the filesystem a new chat's private
# worktree would be created on has less than a hundred gibibytes left.
# Mirrored from WORKSPACE_SPACE_CRITICAL_COLOR in the Mutator.
MUTATOR_WORKSPACE_SPACE_CRITICAL_COLOR = _colour("mutator", "sidebar.workspace_space_critical")
# The attention sign the title bar carries while any chat waits for its human.
# It is drawn after everything else, so a raised card's shade never reaches
# it. Mirrored from ATTENTION_BADGE_COLOR in the Mutator.
MUTATOR_ATTENTION_BADGE_COLOR = _colour("mutator", "sidebar.attention_sign")
# The shade the raw-diagnostics card lays over its whole window before drawing
# itself, and how much of what is under it survives. Mirrored from
# render_diagnostic_consent, shade_rect, and blend_pixel in the Mutator.
MUTATOR_MODAL_SHADE_COLOR = _colour("mutator", "card.modal_veil")
MUTATOR_MODAL_SHADE_ALPHA = _opacity("mutator", "card.modal_veil")
# Loaded full-route guests took >20s for 11 captures with the first blink in capture 11; 60s covers
# two blink sightings at one column to prove caret motion stopped.
MUTATOR_CARET_SETTLE_SECONDS = 60.0
# Mirrored from AGENT_RESPONSE_STALL_TIMEOUT; waiting past 30s verifies a permission-card-blocked
# turn retains its card binding rather than timing out.
MUTATOR_AGENT_RESPONSE_STALL_SECONDS = 30
# Mirrored from CURSOR_FILL_RGBA, CURSOR_OUTLINE_RGBA, CURSOR_OUTLINE, CURSOR_POLYGON: row n under
# hotspot has n fill px framed by outline; fast-move scaling keeps left/45-deg edges fixed (tested
# by the_arrow_under_its_tip_reads_the_same_however_large_it_is_drawn in
# crates/seeddesk-desktop/src/main.rs).
CURSOR_FILL_COLOR = _colour("shell", "pointer_fill")
CURSOR_OUTLINE_COLOR = _colour("shell", "pointer_outline")
CURSOR_TOP_ROW = 1
CURSOR_BOTTOM_ROW = 11
# Mirrored from resize_icon_runs (10.5 logical px from hotspot along axis, scaled and rounded
# outward); 48 px bounds the highest scale driven by this suite.
RESIZE_ARROW_REACH = 48
# Mirrored from DESKTOP_KEY_REPEAT_POLICY; broker advertises it for client-side repeat while shell
# fields repeat on the exact same schedule.
KEY_REPEAT_DELAY_SECONDS = 0.6
BWRAP_PROBE_COMMAND = (
    "/usr/bin/bwrap --die-with-parent --new-session --unshare-pid "
    "--cap-drop ALL --ro-bind / / --proc /proc --dev /dev "
    "--tmpfs /run --tmpfs /tmp --clearenv "
    "--setenv HOME /tmp/seeddesk-preflight-home "
    "--dir /tmp/seeddesk-preflight-home -- /bin/true"
)
