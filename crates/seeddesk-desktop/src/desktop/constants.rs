#[cfg(test)]
pub(super) const TERMINAL_WIDTH: i32 = 900;
#[cfg(test)]
pub(super) const TERMINAL_HEIGHT: i32 = 600;
/// A test-only stand-in for the removed static terminal recipe. Broad shell
/// behavior tests need two ordinary own applications; production state has no
/// such registry identity; state migration uses literal legacy values.
#[cfg(test)]
pub(super) const TERMINAL_APPLICATION_ID: &str = "terminal";
pub(super) const MUTATOR_WIDTH: i32 = 980;
pub(super) const MUTATOR_HEIGHT: i32 = 720;
pub(super) const MUTATOR_APPLICATION_ID: &str = "mutator";
pub(super) const DEPENDENCY_UPDATES_PARAMETER: &str = "dependency-updates";
pub(super) const DEPENDENCY_UPDATES_ARGUMENT_PREFIX: &str = "--seeddesk-dependency-updates=";
/// The Mutator launch parameter a press on the Rust row passes: the release
/// it offers, for which the Mutator prepares the Rust upgrade chat.
pub(super) const RUST_TOOLCHAIN_UPGRADE_PARAMETER: &str = "rust-toolchain-upgrade";
pub(super) const RUST_TOOLCHAIN_UPGRADE_ARGUMENT_PREFIX: &str =
    "--seeddesk-rust-toolchain-upgrade=";
pub(super) const MUTATOR_APPLICATION_CRASH_PARAMETER: &str = "application-crash";
pub(super) const MUTATOR_APPLICATION_CRASH_TIMEOUT_MILLIS: u64 = 60_000;
/// The Mutator launch parameter with which a recovered desktop asks for the
/// investigation of the appearance it abandoned. Its helper is bounded and
/// retried exactly like an application crash's.
pub(super) const MUTATOR_APPEARANCE_CRASH_PARAMETER: &str = "appearance-crash";
/// Retry budget for timed-out crash helpers (disk sync under load can exceed the 60s timeout);
/// failed helpers are not retried, and helpers deduplicate by incident so retries are safe.
pub(super) const MAX_APPLICATION_CRASH_REPORT_ATTEMPTS: u32 = 3;
pub(super) const MAX_REPORTED_APPLICATION_CRASHES: usize = 32;
pub(super) const MAX_PENDING_APPLICATION_CRASH_REPORTS: usize = 8;
pub(super) const MERGE_MANAGER_APPLICATION_ID: &str = "merge-manager";
/// Repository-native terminal used unconditionally for Super+Q and "Open Terminal Here", as
/// fallback when xdg-terminals.list names none, and as migration target for legacy terminal pins.
pub(super) const SEEDTERM_APPLICATION_ID: &str = "seedterm";
/// Must match apps/task-manager/seeddesk-app.toml; Ctrl+Shift+Escape resolves it and its window
/// size from the active catalog and opens nothing if the catalog omits it.
pub(super) const TASK_MANAGER_APPLICATION_ID: &str = "task-manager";
/// Must match apps/file-explorer/seeddesk-app.toml; Super+E resolves it and its window size from
/// the active catalog and opens nothing if omitted.
pub(super) const FILE_EXPLORER_APPLICATION_ID: &str = "file-explorer";
/// Env var name is mirrored in File Explorer's portal_chooser module.
pub(super) const DESKTOP_REQUEST_ENV: &str = "SEEDDESK_DESKTOP_REQUEST";
pub(super) const DESKTOP_REQUEST_PARAMETER: &str = "desktop-request";
/// Startup env/parameter for launch purpose; SeedTerm isolates AGENT_LAUNCH_PURPOSE tabs in their
/// own cgroup for Test Jobs. Only the Mutator's terminal request may set it; all other launches
/// must leave it unset.
pub(super) const LAUNCH_PURPOSE_ENV: &str = "SEEDDESK_LAUNCH_PURPOSE";
pub(super) const LAUNCH_PURPOSE_PARAMETER: &str = "launch-purpose";
pub(super) const AGENT_LAUNCH_PURPOSE: &str = "agent";
pub(super) const FILE_CHOOSER_TICKET_PREFIX: &str = "file-chooser:";
pub(super) const FILE_CHOOSER_SERVICE: &str = "file_chooser";
/// The revision of the conversation between this desktop and the window it
/// opens to put a file question. A window built against another revision is
/// refused by its number rather than misread.
pub(super) const FILE_CHOOSER_SERVICE_VERSION: u32 = 1;
/// 30s claim timeout balances cold start under load against timely refusal; 1050x752 lets the
/// shared 900x620-capped panel (which takes 6/7 of its container) reach max size with room for the
/// requester header.
pub(super) const FILE_CHOOSER_CLAIM_MICROS: u64 = 30_000_000;
pub(super) const FILE_CHOOSER_WINDOW_WIDTH: i32 = 1050;
pub(super) const FILE_CHOOSER_WINDOW_HEIGHT: i32 = 752;
pub(super) const KEYBOARD_SERVICE: &str = "keyboard";
/// Must match apps/settings/seeddesk-app.toml; the sole app authorized to mutate machine-wide
/// settings (seat, appearance, startup, keyboard, shortcuts, locale). Hardcoded here and verified
/// against the catalog rather than trusting caller claims.
pub(crate) use seeddesk_core::shell_protocol::SETTINGS_APPLICATION_ID;
/// Must match apps/text-from-picture/seeddesk-app.toml; headless clipboard converter never launched
/// directly—the broker runs it lazily over copied image bytes on first text paste.
pub(super) const TEXT_FROM_PICTURE_APPLICATION_ID: &str = "text-from-picture";
/// 20s OCR paste timeout: a 1920x1080 screen takes ~0.2s on desktop, but busy laptops or 2-core VMs
/// without wide SIMD can take ~10x longer; bounds worst-case wait without hanging paste
/// indefinitely.
pub(super) const TEXT_FROM_PICTURE_TIMEOUT_MILLIS: u64 = 20_000;
/// The most text one picture may be read as. A screen of writing is a few
/// thousand characters; this leaves room for a long document photographed
/// whole without letting one paste retain a megabyte of it.
pub(super) const TEXT_FROM_PICTURE_MAX_BYTES: u64 = 256 * 1024;
/// The picture formats a copy on this desktop arrives in, best first. PNG is
/// what SeedDesk's own capture writes and what nearly every program offers;
/// the other two are what a photograph or an old drawing program offers.
pub(super) const PICTURE_CLIPBOARD_MIME_TYPES: [&str; 3] = ["image/png", "image/bmp", "image/jpeg"];
pub(super) use seeddesk_ui::clipboard::PICTURE_TEXT_MIME_TYPE;
/// Fallback window size only when an unknown launched program specifies no size of its own
/// (programs normally choose their own geometry).
pub(super) const OPENED_WINDOW_WIDTH: i32 = 1000;
pub(super) const OPENED_WINDOW_HEIGHT: i32 = 680;
pub(super) const FILE_OPENER_APPLICATION_ID: &str = "file-opener";
/// The launch parameter the generic file opener takes: the absolute path to
/// open. Repository apps use the protocol's identically named typed slot.
pub(super) const OPEN_PATH_PARAMETER: &str = "path";
/// Shared registry entry for all installed desktop entries: declares the launch environment
/// (session bus, cwd, X server) while receiving the command line, avoiding mirroring the system app
/// DB in the broker.
pub(super) const DESKTOP_ENTRY_APPLICATION_ID: &str = "desktop-entry";
pub(super) const INPUT_METHOD_APPLICATION_ID: &str = "input-method";
pub(super) const DESKTOP_ENTRY_COMMAND_PARAMETER: &str = "command";
/// The generic registry route for a desktop entry which asks for standard
/// `org.freedesktop.Application` activation instead of executing `Exec`.
pub(super) const DESKTOP_ENTRY_DBUS_APPLICATION_ID: &str = "desktop-entry-dbus";
/// A bounded typed application call on a fresh bus. Generation policy supplies
/// the separately approved service and current activation authority.
pub(super) const DESKTOP_ENTRY_DBUS_PAYLOAD_APPLICATION_ID: &str = "desktop-entry-dbus-payload";
pub(super) const DESKTOP_ENTRY_DBUS_OPEN_APPLICATION_ID: &str = "desktop-entry-dbus-open";
pub(super) const DESKTOP_ENTRY_NATIVE_PAYLOAD_APPLICATION_ID: &str = "desktop-entry-native-payload";
/// The registry entries installed programs run under: generic launches that
/// stand for whatever desktop entry they were started for, so their id names
/// no program. A question about one names the entry SeedDesk started.
pub(super) const OUTSIDE_PROGRAM_LAUNCHES: [&str; 7] = [
    DESKTOP_ENTRY_APPLICATION_ID,
    DESKTOP_ENTRY_DBUS_APPLICATION_ID,
    DESKTOP_ENTRY_DBUS_PAYLOAD_APPLICATION_ID,
    DESKTOP_ENTRY_DBUS_OPEN_APPLICATION_ID,
    DESKTOP_ENTRY_NATIVE_PAYLOAD_APPLICATION_ID,
    FILE_OPENER_APPLICATION_ID,
    super::autostart::AUTOSTART_APPLICATION_ID,
];
pub(super) const NATIVE_IDENTITY_PARAMETER: &str = "native-identity";
pub(super) const DESKTOP_ENTRY_DBUS_NAME_PARAMETER: &str = "dbus-name";
pub(super) const DESKTOP_ENTRY_DBUS_ACTION_PARAMETER: &str = "dbus-action";
/// The optional `file:` URI a D-Bus-activatable entry is handed through the
/// standard `Open` call instead of `Activate`, and the prefix the holder
/// tells that argument apart from a desktop action by.
pub(super) const DESKTOP_ENTRY_DBUS_OPEN_PARAMETER: &str = "dbus-open";
pub(super) use crate::session_bus_contract::{
    DESKTOP_ENTRY_DBUS_OPEN_PREFIX, SEEDDESK_ASSOCIATION_PREFIX, SEEDDESK_ASSOCIATION_SUFFIX,
};
pub(super) const PROCESS_SELF_EXECUTABLE: &str = "/proc/self/exe";
/// Parses desktop-entry command strings into an argv for the kernel; arguments arrive quoted so
/// /bin/sh performs no word splitting, globbing, or expansion.
pub(super) const SHELL_PATH: &str = "/bin/sh";
/// Generation-bundled helper keeping a launch's private D-Bus alive as long as any spawned program
/// uses it (outliving short-lived launchers) while preserving the broker's launch/namespace
/// boundary.
pub(super) const SESSION_BUS_HOLDER_ARTIFACT: &str = "session-bus-holder";
pub(super) const DBUS_SESSION_CONFIG_PATH: &str = "/usr/share/dbus-1/session.conf";
/// What this desktop keeps inside the session's runtime directory: the
/// configuration every launched program's session bus is started from, and the
/// directory those buses listen in.
pub(super) const SESSION_RUNTIME_DIRECTORY: &str = "seeddesk";
pub(super) const SESSION_BUS_DIRECTORY: &str = "bus";
pub(super) const SESSION_BUS_CONFIGURATION: &str = "bus.conf";
/// The configuration a sandboxed application's bus runs on, beside [`SESSION_BUS_CONFIGURATION`].
pub(super) const SANDBOX_BUS_CONFIGURATION: &str = "sandbox-bus.conf";
/// Broker boundary: the broker only composites and pipes raw rectangle pixels to this
/// registry-declared app, keeping all encoding logic out of the broker.
pub(super) const RECORDER_APPLICATION_ID: &str = "screen-recorder";
pub(super) const SAVER_APPLICATION_ID: &str = "recording-saver";
pub(super) const RECORDER_ARTIFACT: &str = "recorder";
/// Registry slot parameters for the recorder; width, height, and frame rate must all be passed
/// because raw stdin frames carry no header.
pub(super) const RECORDER_FRAME_WIDTH_PARAMETER: &str = "frame-width";
pub(super) const RECORDER_FRAME_HEIGHT_PARAMETER: &str = "frame-height";
pub(super) const RECORDER_FRAME_RATE_PARAMETER: &str = "frame-rate";
pub(super) const RECORDER_OUTPUT_PARAMETER: &str = "output-path";
pub(super) const RECORDER_QUALITY_PARAMETER: &str = "quality";
pub(super) const RECORDER_MICROPHONE_PARAMETER: &str = "microphone-source";
pub(super) const RECORDER_SYSTEM_PARAMETER: &str = "system-source";
/// Monotonic-clock microsecond timestamp when recording consent began; the recorder anchors
/// timeline timestamps here rather than process start so slow launches don't drop opening seconds.
pub(super) const RECORDER_CONSENT_STARTED_PARAMETER: &str = "consent-started";
pub(super) const MEDIA_INPUT_PARAMETER: &str = "input-path";
pub(super) const MEDIA_DESTINATION_PARAMETER: &str = "destination";
pub(super) const MEDIA_FILENAME_PARAMETER: &str = "filename";
/// Final destination under the session home; recordings encode in the private draft directory below
/// and are moved here only once encoding finishes.
pub(super) const RECORDING_DIRECTORY_NAME: &str = "Videos";
pub(super) const RECORDING_FILE_PREFIX: &str = "SeedDesk-";
pub(super) const RECORDING_FILE_SUFFIX: &str = ".mp4";
/// Session-bus-holder mode (must stay in sync with picture_saver::ARGUMENT) that writes Print
/// screenshots to Pictures using a SeedDesk-<timestamp> stem.
pub(super) const PICTURE_SAVER_APPLICATION_ID: &str = "picture-saver";
/// The bundled picture editor a saved Print picture's Edit opens it in. Its
/// own `apps/paint/seeddesk-app.toml` names it.
pub(super) const PAINT_APPLICATION_ID: &str = "paint";
pub(super) const PICTURE_SAVER_ARGUMENT: &str = "--seeddesk-save-picture";
pub(super) const PICTURE_NAME_PARAMETER: &str = "picture-name";
pub(super) const PICTURE_SAVE_SERVICE: &str = "picture_save";
pub(super) const PICTURE_SAVE_SERVICE_VERSION: u64 = 1;
pub(super) const RECORDING_DRAFT_COMPONENTS: [&str; 4] =
    [".local", "state", "seeddesk", "recordings"];
/// Must stay in sync with DraftMetadata in the recorder.
pub(super) const RECORDING_SIDECAR_VERSION: u32 = 3;
pub(super) const RECORDING_JOB_TIMEOUT_MILLIS: u64 = 5 * 60 * 1000;
/// How long the bar says what became of a recording after it ends, in the
/// clock's own seconds. Long enough to read across the desk, short enough that
/// the bar is the clock again by the time anybody looks back at it.
pub(super) const RECORDING_NOTICE_SECONDS: u32 = 6;
pub(super) const MUTATOR_PATH_ENV_SUFFIX: &str =
    "/.local/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
pub(super) use seeddesk_shell_paint::MUTATOR_FONT_PATH;
pub(super) const TRUSTED_CONTROLLER_ENV: &str = "SEEDDESK_CONTROLLER_PATH";

pub(super) const TERMINAL_EVDEV_CODE: u32 = 16;
/// Physical key below Escape (US ` / DE ^); bound by evdev position rather than keysym so
/// Super+grave muscle memory works across keyboard layouts.
pub(super) const DROPDOWN_TERMINAL_EVDEV_CODE: u32 = 41;
/// Super+Alt with C shows or hides the camera inset, and with [ and ] steps
/// its size down and up.
pub(super) const CAMERA_INSET_EVDEV_CODE: u32 = 46;
pub(super) const CAMERA_SMALLER_EVDEV_CODE: u32 = 26;
pub(super) const CAMERA_LARGER_EVDEV_CODE: u32 = 27;
/// S: with Super it brings the scratchpad's windows out in turn and puts
/// them away, and with Super+Shift it sends a window there or takes it out.
pub(super) const SCRATCHPAD_EVDEV_CODE: u32 = 31;
/// G: with Super it makes the focused window a tab of the window used before
/// it, or takes it out of its group.
pub(super) const TAB_GROUP_EVDEV_CODE: u32 = 34;
/// L key (KEY_L): locks the session under Super.
pub(super) const LOCK_EVDEV_CODE: u32 = 38;
pub(super) const MUTATOR_EVDEV_CODE: u32 = 30;
pub(super) const FILES_EVDEV_CODE: u32 = 18;
/// K, which shows every desktop shortcut under Super: the key other tiling
/// desktops use for their cheat sheet, so a person arriving from one finds it
/// where they look.
pub(super) const SHORTCUT_SHEET_EVDEV_CODE: u32 = 37;
/// The two keys a keyboard prints the Windows logo on. Held, each is the Super
/// every shortcut here is built on; tapped on its own, either one is the Menu
/// button in key form.
pub(super) const LEFT_SUPER_EVDEV_CODE: u32 = 125;
pub(super) const RIGHT_SUPER_EVDEV_CODE: u32 = 126;
/// Linux calls the Print key `KEY_SYSRQ` after its second, modified meaning;
/// pressed on its own it is the Print key every keyboard prints on the cap.
pub(super) const PRINT_EVDEV_CODE: u32 = 99;
/// Evdev volume keys (shared by media keys and rotary knobs); intercepted unconditionally by the
/// desktop regardless of modifiers or focused/modal window.
pub(super) const MUTE_EVDEV_CODE: u32 = 113;
pub(super) const VOLUME_DOWN_EVDEV_CODE: u32 = 114;
pub(super) const VOLUME_UP_EVDEV_CODE: u32 = 115;
/// Excludes KEY_PAUSE (119, PC Pause/Break); consumer pause is KEY_PAUSECD.
pub(super) const PLAY_PAUSE_EVDEV_CODE: u32 = 164;
pub(super) const NEXT_SONG_EVDEV_CODE: u32 = 163;
pub(super) const PREVIOUS_SONG_EVDEV_CODE: u32 = 165;
pub(super) const STOP_CD_EVDEV_CODE: u32 = 166;
pub(super) const PLAY_CD_EVDEV_CODE: u32 = 200;
pub(super) const PAUSE_CD_EVDEV_CODE: u32 = 201;
pub(super) const PLAY_EVDEV_CODE: u32 = 207;
/// Tab, which steps the window switcher while Alt is held down and the Start
/// menu's category rail while one stands open.
pub(super) const TAB_EVDEV_CODE: u32 = 15;
/// The R of Super+R, which starts resizing the focused window.
pub(super) const RESIZE_EVDEV_CODE: u32 = 19;
/// The T of Super+T, which floats a tiled window, and of Super+Shift+T, which
/// chooses how the desktop arranges its windows.
pub(super) const TILE_EVDEV_CODE: u32 = 20;
/// F4 key (KEY_F4): Alt+F4 requests the focused window to close (standard cross-desktop shortcut).
pub(super) const CLOSE_WINDOW_EVDEV_CODE: u32 = 62;
/// F1 through F10, which select the virtual desktops while Super is held.
/// Their physical evdev positions are stable across keyboard layouts.
pub(super) const DESKTOP_EVDEV_CODES: [u32; 10] = [59, 60, 61, 62, 63, 64, 65, 66, 67, 68];
/// The keys that walk a list a page and an end at a time, which the open Start
/// menu answers. Like every editing key, they say the same thing on every
/// keyboard layout and so are read by code.
pub(super) const HOME_EVDEV_CODE: u32 = 102;
pub(super) const PAGE_UP_EVDEV_CODE: u32 = 104;
pub(super) const END_EVDEV_CODE: u32 = 107;
pub(super) const PAGE_DOWN_EVDEV_CODE: u32 = 109;
/// The arrow keys, which move and size the focused window under Super.
pub(super) const UP_EVDEV_CODE: u32 = 103;
pub(super) const LEFT_EVDEV_CODE: u32 = 105;
pub(super) const RIGHT_EVDEV_CODE: u32 = 106;
pub(super) const DOWN_EVDEV_CODE: u32 = 108;
/// The keys the open snipping tool answers. They are the tool's own for as
/// long as it stands: the tool is modal, so a digit that would otherwise reach
/// the bars' window strip picks one of its modes instead.
pub(super) const ESCAPE_EVDEV_CODE: u32 = 1;
pub(super) const DIGIT_ONE_EVDEV_CODE: u32 = 2;
pub(super) const DIGIT_TWO_EVDEV_CODE: u32 = 3;
pub(super) const DIGIT_THREE_EVDEV_CODE: u32 = 4;
pub(super) const DIGIT_FOUR_EVDEV_CODE: u32 = 5;
pub(super) const DIGIT_FIVE_EVDEV_CODE: u32 = 6;
/// The rest of the number row, which nothing but the window strip's own
/// shortcut has a meaning for.
pub(super) const DIGIT_SIX_EVDEV_CODE: u32 = 7;
pub(super) const DIGIT_SEVEN_EVDEV_CODE: u32 = 8;
pub(super) const DIGIT_EIGHT_EVDEV_CODE: u32 = 9;
pub(super) const DIGIT_NINE_EVDEV_CODE: u32 = 10;
pub(super) const SYSTEM_AUDIO_EVDEV_CODE: u32 = 31;
pub(super) const MICROPHONE_EVDEV_CODE: u32 = 50;
/// C, in the open snipping tool, puts the camera into the recording.
pub(super) const SNIP_CAMERA_EVDEV_CODE: u32 = 46;
/// The key a laptop puts beside its microphone: `KEY_MICMUTE`. It is the
/// microphone's own mute key rather than a letter with a modifier, so it means
/// exactly one thing wherever it is pressed.
pub(super) const MICROPHONE_MUTE_EVDEV_CODE: u32 = 248;
pub(super) const BRIGHTNESS_DOWN_EVDEV_CODE: u32 = 224;
pub(super) const BRIGHTNESS_UP_EVDEV_CODE: u32 = 225;
/// Super+1..9 jumps to the Nth leftmost slot on the bar's window strip (capped at 9 for the number
/// row); listed explicitly rather than as a range to avoid assuming contiguous evdev codes.
pub(super) const BAR_PLACE_EVDEV_CODES: [u32; 9] = [
    DIGIT_ONE_EVDEV_CODE,
    DIGIT_TWO_EVDEV_CODE,
    DIGIT_THREE_EVDEV_CODE,
    DIGIT_FOUR_EVDEV_CODE,
    DIGIT_FIVE_EVDEV_CODE,
    DIGIT_SIX_EVDEV_CODE,
    DIGIT_SEVEN_EVDEV_CODE,
    DIGIT_EIGHT_EVDEV_CODE,
    DIGIT_NINE_EVDEV_CODE,
];
pub(super) const RETURN_EVDEV_CODE: u32 = 28;
pub(super) const SPACE_EVDEV_CODE: u32 = 57;
/// Lock-screen passphrase editing keys matched by layout-independent evdev code, while character
/// input is read from KeyPress::text.
pub(super) const BACKSPACE_EVDEV_CODE: u32 = 14;
pub(super) const DELETE_EVDEV_CODE: u32 = 111;
pub(super) const KEYPAD_ENTER_EVDEV_CODE: u32 = 96;
/// U, which clears the whole field when Ctrl is held — the same erasure a
/// terminal line editor answers Ctrl+U with.
pub(super) const CLEAR_LINE_EVDEV_CODE: u32 = 22;
/// X, C, and V: cut, copy, and paste at a field of this shell's own, under the
/// three combinations every other field on this machine answers them with.
pub(super) const CUT_EVDEV_CODE: u32 = 45;
pub(super) const COPY_EVDEV_CODE: u32 = 46;
pub(super) const PASTE_EVDEV_CODE: u32 = 47;
/// The full stop key, which with Super opens the Start menu on the emoji.
pub(super) const EMOJI_EVDEV_CODE: u32 = 52;
/// A, which selects the whole of a field when Ctrl is held. It is the same key
/// the Mutator stands on under Super: which modifier is held is the whole of
/// what tells a shortcut aimed at the desktop from one aimed at a field.
pub(super) const SELECT_ALL_EVDEV_CODE: u32 = 30;
/// Defensive cap (far above actual broker cooldowns) clamping broker-reported lock delays so a
/// bogus value cannot indefinitely block passphrase entry.
pub(super) const MAX_LOCK_COOLDOWN_MICROS: u64 = 60_000_000;
/// Lock-screen countdown wakeup interval (250ms): responsive enough for whole-second countdowns
/// without forcing display-refresh-rate recomposition while locked.
pub(super) const LOCK_COUNTDOWN_MICROS: u64 = 250_000;
/// 500ms grace delay before the lock screen's Switch User button accepts presses, preventing
/// accidental activation when idle/sleep triggers lock unexpectedly.
pub(super) const SWITCH_USER_SETTLE_MICROS: u64 = 500_000;
pub(super) const SCREEN_CAPTURE_MIME_TYPE: &str = "image/png";
/// Clipboard MIME types for copied file paths (finished recordings, desktop entries): text/uri-list
/// for file managers/chat apps, plus both plain-text spellings as fallback.
pub(super) const URI_LIST_MIME_TYPE: &str = "text/uri-list";
pub(super) const PLAIN_TEXT_MIME_TYPES: [&str; 2] = ["text/plain;charset=utf-8", "text/plain"];
pub(super) const MAX_RECORDING_FILENAME_BYTES: usize = 180;
/// evdev BTN_LEFT, the confirming button of the modal widget picker.
pub(super) const PRIMARY_POINTER_BUTTON: u32 = 0x110;
/// evdev BTN_RIGHT; cancels the modal widget picker like Escape so pointer-initiated picks can be
/// exited without reaching for the keyboard.
pub(super) const SECONDARY_POINTER_BUTTON: u32 = 0x111;
