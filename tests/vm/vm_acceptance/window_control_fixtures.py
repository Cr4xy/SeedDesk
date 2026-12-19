"""
Data contracts for window-control scenarios; ordinary scenario code receives no Guest, shell, raw
click, or capture buffer.
Take Over panel buttons and the desktop window picker publish no semantic selector, so those
physical geometry presses are declared as experiments rather than surface operations; the file-based
MCP wire is fixture control, not an input transport.
"""
from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
from typing import Optional, Protocol

from .operation import Deadline


# The clean project this case clones for itself so it needs no conversation
# history, and the fixed guest paths the fake provider, its MCP wire and the
# native probe fixtures agree on. None of these borrows a host name.
WINDOW_CONTROL_PROJECT = "/home/seedtest/WindowControlSeedDesk"
STATE_DIR = "/home/seedtest/.codex"
REQUEST_PATH = f"{STATE_DIR}/seeddesk-window-request.json"
RESPONSE_PATH = f"{STATE_DIR}/seeddesk-window-response.json"
READY_MARKER = f"{STATE_DIR}/seeddesk-window-ready"
CAPTURE_PATH = f"{STATE_DIR}/seeddesk-window-capture.png"
EXIT_MARKER = "/home/seedtest/.window-control-exit"
EXIT_READY_MARKER = f"{EXIT_MARKER}.ready"
EXIT_CONSUMED_MARKER = f"{EXIT_MARKER}.consumed"
RESULT_MARKER = "/home/seedtest/.window-control-result"
X11_DIR = "/home/seedtest/.window-x11"
CHOOSER_STATE = "/home/seedtest/.window-chooser.json"
PRIVATE_PASTE = "/home/seedtest/.window-private-paste"
INPUT_CLIENT_SCRIPT = "/home/seedtest/window-input-client.py"
INPUT_CLIENT_LOG = "/home/seedtest/window-input-client.log"


@dataclass(frozen=True)
class WindowControlSession:
    """Disposable window-control desktop session; `identity` is populated once the hosting chat is
    prepared.
    """

    project_root: str
    identity: Optional[str] = None


class WindowControlExperiment(Enum):
    """Physical keyboard/pointer steps lacking an aimed surface identity (takeover panel controls,
    window picker, alt-tab walks, and bootstrap).
    """

    OPEN_HOSTED_CHAT = "open the Mutator, start a fresh chat and send its opening"
    OPEN_TAKEOVER = "press the Take Over header control"
    PICK_WINDOW = "press one desktop point to pick the window under it"
    PANEL_CONTROL = "press one measured takeover-panel control once"
    PRESS_KEYS = "press one chord of the person's own physical keyboard"
    RAISE_WINDOW = "walk the switcher to raise one window to the front"
    RESTORE_MUTATOR = "focus the same Mutator through its inert header without a key press"
    LAUNCH_MENU_TERMINAL = "launch a terminal through the desktop menu"
    PREPARE_CALCULATOR = "make the real Calculator available from the menu"
    GRANT_CLIENT = "raise, pick and Allow one ordinary toolkit window"
    START_INPUT_CLIENT = "launch one toolkit or browser input client through the terminal"
    CANCEL_OBSERVATION = "press a physical key to cancel a running browser observation"
    COPY_ONE_SCREEN = "press Print and copy one whole screen to the person's own clipboard"
    X11_CURSOR_SCANOUT = "an unnamed X11 cursor surface reaches scanout at its scale and hotspot"
    X11_POPUP_SCANOUT = "the ungranted X11 popup pixels have reached actual scanout"


@dataclass(frozen=True)
class OpenHostedChat:
    session: WindowControlSession


@dataclass(frozen=True)
class OpenTakeover:
    #: The provider is still active, so Stop occupies the outer header slot.
    beside_stop: bool


@dataclass(frozen=True)
class PickWindow:
    x: int
    y: int
    name: str


@dataclass(frozen=True)
class PanelControl:
    action: str
    slot: int
    count: int


@dataclass(frozen=True)
class CopyOneScreen:
    #: The person copies the screen the pointer stands on through the desktop's
    #: own snipping tool; the handler answers the composed capture's byte count.
    pass


@dataclass(frozen=True)
class PressKeys:
    #: One or more physical key chords pressed in order, e.g. ``("esc",)``.
    keys: tuple[str, ...]


@dataclass(frozen=True)
class RaiseWindow:
    window_id: int


@dataclass(frozen=True)
class RestoreMutator:
    window_id: int


@dataclass(frozen=True)
class X11CursorScanout:
    window_id: int


@dataclass(frozen=True)
class X11PopupScanout:
    window_id: int


@dataclass(frozen=True)
class LaunchMenuTerminal:
    pass


@dataclass(frozen=True)
class PrepareCalculator:
    pass


@dataclass(frozen=True)
class GrantClient:
    window_id: int


@dataclass(frozen=True)
class StartInputClient:
    toolkit: str
    backend: str
    path: str
    latency: bool


@dataclass(frozen=True)
class CancelObservation:
    info: dict


class WindowControlFixtures(Protocol):
    """Protocol boundary for finite fixture control: no command strings, arbitrary paths, capture
    buffers, or physical input transport cross this interface (MCP replies return as parsed JSON
    dicts).
    """

    def prepare(self, *, latency: bool, deadline: Deadline, fault: bool = False) -> WindowControlSession: ...

    def await_ready(self, *, deadline: Deadline) -> str: ...

    def exchange(self, arguments: dict, *, retry_busy: bool = True,
                 deadline: Deadline) -> dict: ...

    def wait_status(self, predicate: object, *, deadline: Deadline) -> dict: ...

    def finish_wire(self, *, expect_stopped: bool, deadline: Deadline) -> None: ...

    def observe(self, *, deadline: Deadline) -> dict: ...

    def window(self, application: str, *, deadline: Deadline) -> dict: ...

    def placed(self, window_id: int, *, deadline: Deadline) -> dict: ...

    def new_windows_since(self, existing: tuple[int, ...], *, deadline: Deadline) -> tuple[dict, ...]: ...

    def await_new_mapped(self, existing: tuple[int, ...], *, deadline: Deadline) -> dict: ...

    def mapped_gone(self, window_id: int, *, deadline: Deadline) -> None: ...

    def await_path(self, path: str, *, present: bool = True, deadline: Deadline) -> None: ...

    def poke(self, path: str, contents: Optional[str] = None, *, deadline: Deadline) -> None: ...

    def read_marker(self, path: str, *, deadline: Deadline) -> str: ...


    def xwayland_displays(self, *, deadline: Deadline) -> tuple[str, ...]: ...

    def await_clipboard(self, display: str, query: str, expected: str, *,
                        deadline: Deadline) -> None: ...

    def clipboard_bytes(self, display: str, *, deadline: Deadline) -> bytes: ...

    def x11_private_paste(self, terminal_id: int, terminal_geometry: dict, agent_display: str,
                          *, deadline: Deadline) -> None: ...

    def file_chooser_flow(self, terminal_id: int, terminal_geometry: dict,
                          before_family: tuple[int, ...], *, deadline: Deadline) -> None: ...

    def popup_capture(self, window_id: int, *, present: bool, deadline: Deadline) -> dict: ...

    def kill_agent_xclip(self, *, deadline: Deadline) -> None: ...

    def deploy_input_client(self, *, deadline: Deadline) -> None: ...

    def await_client(self, path: str, predicate: object, description: str, *,
                     deadline: Deadline) -> dict: ...

    def verify_calculator(self, info: dict, *, deadline: Deadline) -> None: ...

    def drive_toolkit_client(self, toolkit: str, backend: str, info: dict, path: str, url: str,
                             *, deadline: Deadline) -> None: ...

    def drive_browser_head(self, info: dict, path: str, backend: str, url: str,
                           *, deadline: Deadline) -> None: ...

    def prepare_cancellation(self, info, path, url, *, deadline: Deadline) -> None: ...

    def browser_animated(self, info: dict, path: str, url: str, *, deadline: Deadline) -> None: ...

    def browser_after_cancel(self, info: dict, path: str, cancelled: dict, *, deadline: Deadline) -> None: ...

    def measure_browser_latency(self, backend: str, info: dict, path: str, url: str,
                                *, deadline: Deadline) -> None: ...

    def retain_client_logs(self, toolkit: str, backend: str, path: str, *,
                           deadline: Deadline) -> None: ...

    def stop_input_client(self, toolkit: str, backend: str, path: str, *,
                          deadline: Deadline) -> None: ...

    def capture_failure(self, error: BaseException, *, deadline: Deadline) -> None: ...
