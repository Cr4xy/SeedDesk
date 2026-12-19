"""
Pure data contracts for the disposable SSHFS scenario: ordinary code gets no Guest, shell, raw
input, or signals, using published network-control/question-<id>-<serial>-<n> identities (preventing
stale answer reuse).
Plain/chooser fields publish no editor value (verified via service listing), and the secret field is
intentionally valueless (using the parent's masked credential wire).
"""
from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
from typing import Protocol

from .operation import Deadline
from .ui_outcomes import ControlRef, ReceiverRef, WindowRef


# Fixed loopback ports for the two disposable sshd instances. A foreign listener
# on either is a fault, never adopted (see the source's refusal).
PRIMARY_PORT = 22341
JUMP_PORT = 22342

# The three headings the panel wears; the window scope names its modal by them.
PANEL_LIST_TITLE = "Network Locations"
PANEL_FORM_TITLE = "Add / edit network location"
PANEL_HOSTS_TITLE = "Choose a configured SSH host"

# The identities the panel gives the controls it numbers itself. They are the
# same on every page and at every window size; a label is presentation.
CLOSE_CONTROL = "network-control-0"
OPEN_CONNECT_CONTROL = "network-control-2"
DISCONNECT_CONTROL = "network-control-3"
OPEN_TERMINAL_CONTROL = "network-control-8"
SERVER_FIELD = "network-control-10"
FOLDER_FIELD = "network-control-11"
NAME_FIELD = "network-control-12"
CONNECT_CONTROL = "network-control-15"
# One control: "Choose configured host" on the form, "Back to location" on the host page.
CHOOSE_HOST_CONTROL = "network-control-17"
REFRESH_HOSTS_CONTROL = "network-control-18"
# Question controls carry the saved location and current question serial.
# "Continue" for a secret question, "Accept" for a host-key confirmation.
ANSWER_CONTROL = 19
CANCEL_ANSWER_CONTROL = 20
SECRET_FIELD = 23
SECRET_FIELD_LABEL = "Password or passphrase (not saved)"


def question_control(question: SshfsQuestion, control: int) -> str:
    return f"network-question-{question.location_id}-{question.serial}-{control}"


def connection_row(location_id: str) -> str:
    """The panel row of one saved location, following it across reordering."""
    return "network-connection-" + location_id


def host_row(alias: str) -> str:
    return "network-host-" + alias


# A provider label carries at most this many characters; a longer one is cut
# to one less and ended with an ellipsis. A notice is matched as displayed.
MAX_LABEL_CHARS = 96
ELLIPSIS = "…"


def status_label(text: str) -> str:
    # widget::label_of folds controls/whitespace before applying its label bound.
    normalized = "".join(
        " " if ord(character) < 0x20 or 0x7f <= ord(character) <= 0x9f else character
        for character in text
    )
    label = " ".join(normalized.split()) or " "
    if len(label) <= MAX_LABEL_CHARS:
        return label
    return label[:MAX_LABEL_CHARS - 1] + ELLIPSIS


def copy_failed_notice(reason: str) -> str:
    """Exact report for a single failed copy that left nothing behind: refused copies wrote nothing
    and stopped copies removed their hidden partial file, leaving only the batch summary and reason.
    """
    return "0 of 1 item finished; remaining items were not started.\n" + reason


#: The dialog the browser raises over its window for every file operation
#: that failed while the window was waiting on it. Its one button is Close;
#: the status line keeps the reason once it is closed.
ATTENTION_TITLE = "File operation needs attention"


def trash_refused_notice(path: str) -> str:
    return ("Could not move this item to Trash. The original was kept; "
            "Delete Permanently is a separate choice.\n" + path + "\n"
            + SshfsNotice.TRASH_REFUSED.value)


class SshfsNotice(Enum):
    """The browser's exact notice texts, or the reason a stopped copy names."""

    TRASH_REFUSED = ("This network filesystem cannot provide a safe volume-local Trash. "
                     "Leave the item in place or choose Delete Permanently separately.")
    DIFFERENT_FILESYSTEMS = ("These locations are on different filesystems. Copy the item first, "
                             "then decide separately how to remove the original.")
    # The displayed text continues with the two paths; the label's 96 characters
    # are all inside this fixed sentence.
    RENAME_REFUSED = ("This filesystem cannot safely move or rename without replacing another name. "
                      "Nothing was changed. Copy the item instead, then decide separately how to "
                      "remove the original.")
    COPY_CANCELLED = "Copy cancelled."
    #: The start of the notice of a copy whose hidden partial file could not
    #: be removed; its reason varies with the fault.
    COPY_INCOMPLETE = "Copy incomplete."
    #: Reasons a failed copy names, for `copy_failed_notice`.
    NOT_ENOUGH_SPACE = "There is not enough free space to finish."
    PERMISSION_DENIED = "Permission denied (os error 13)"
    READ_ONLY = "Read-only file system (os error 30)"


@dataclass(frozen=True)
class SshfsSession:

    allocation: str
    root: str
    uid: int
    projects: str
    logs: str
    full: str
    denied: str
    copy_source: str
    move_target: str
    large_source: str
    home: str = "/home/seedtest"


@dataclass(frozen=True)
class SshfsConnection:
    """
    Public identity of a saved network location: location_id is the durable bookmark ID (never a
    connection or Askpass Running.token secret).
    local_path is None until an accepted service reply names the mount path.
    """

    location_id: str
    name: str
    local_path: str | None = None


class SshfsConnectionState(Enum):

    DISCONNECTED = "disconnected"
    CONNECTING = "connecting"
    CONNECTED = "connected"
    NEEDS_AUTHENTICATION = "needs_authentication"
    UNAVAILABLE = "unavailable"
    DISCONNECTING = "disconnecting"


@dataclass(frozen=True)
class SshfsQuestion:
    """One authentication question's public identity; its text is not retained."""

    location_id: str
    serial: int
    confirmation: bool
    fingerprint_shown: bool


@dataclass(frozen=True)
class SshfsChooser:

    receiver: ReceiverRef
    window: WindowRef


class SshfsRefusal(Enum):
    """Service refusals the connection record explains, matched by their exact detail."""

    BUSY = "Could not disconnect"
    HELPER_ENDED = "SSHFS ended"
    CHANGED_HOST_KEY = "HOST IDENTIFICATION HAS CHANGED"


class SshfsCredential(Enum):
    """Fixture-owned secrets, named but never carried by ordinary code."""

    ACCOUNT_PASSWORD = "the guest account password the password-only host accepts"
    KEY_PASSPHRASE = "the passphrase protecting the fixture's encrypted key"


class SshfsFault(Enum):
    """What the fault observer does to the disposable server after the first bytes."""

    STOP = "stop"
    KILL = "kill"


class SshfsReload(Enum):
    ACCEPT = "accept"
    REJECT = "reject"


class SshfsEffect(Enum):

    UI_COPY = "the UI copy reached the remote projects folder with its link"
    COPY_CONFLICT = "the second paste made a distinct copy without replacing bytes"
    RAW_NAME_KEPT = "the copy kept the raw filename bytes"
    MATCH_EXECUTED = "the original SSH alias evaluated its configured Match once"
    FOREIGN_KEPT = "forgetting the foreign bookmark left its tmpfs content intact"
    TERMINAL_WROTE_THROUGH = "a write through the local path reached the SSH server"
    TRASH_REFUSED = "the refused Trash left the copy's bytes in place"
    CROSS_FILESYSTEM_MOVE_REFUSED = "the refused cross-filesystem move left source and target alone"
    DRAG_REFUSED = "the refused drag left its source in place and created no target"
    RENAME_REFUSED = "the refused rename changed nothing"
    SAME_FILESYSTEM_MOVE_REFUSED = "the refused same-filesystem move changed nothing"
    NOTEPAD_SAVED = "Notepad saved its document through the remote local path"
    HOST_KEY_RECORDED = "OpenSSH recorded the accepted host key"
    CHANGED_KEY_EVIDENCE_KEPT = "the changed host-key evidence was not rewritten"
    PARTIAL_RETAINED = "an interrupted copy left a bounded partial destination"
    PARTIAL_REMOVED = "the stopped copy removed its unfinished hidden file"
    SOURCE_UNCHANGED = "a refused or partial copy left the source bytes intact"
    FULL_DISK_UNTOUCHED = "the too-small disk received neither the copy nor a hidden partial"
    DENIED_UNTOUCHED = "the refused directory received no destination"
    READ_ONLY_KEPT = "the read-only location accepted no write"
    READ_ONLY_COPY_ABSENT = "the read-only UI copy created no destination"
    NOTE_KEPT = "the remote note survived every saved-location operation"
    OLD_HANDLE_INVALIDATED = "the pre-existing open handle failed after reconnect"


class SshfsNamespaceCheck(Enum):
    """What the pre-existing terminal proves from its own mount namespace."""

    READS_NOTE = "reads the remote note through the propagated mount"
    WRITES_CREATED = "writes a file through the propagated mount"
    READS_HOME_NOTE = "reads the fixture note below the account's remote home"
    READS_LOG = "reads the remote log through the propagated mount"
    READ_ONLY_REFUSED = "reads the log and is refused a write on the read-only mount"
    DEAD_READ_ENOTCONN = "is told the dead FUSE connection is not connected"
    LOCAL_WRITE_REFUSED = "cannot create a local file where the mount stood"


class SshfsExperiment(Enum):
    """The narrow physical steps the ordinary surface cannot express yet."""

    DISPLAY_VT_RELEASE = "switch to the fixture desktop and release the VT chord"
    CONNECT_FORM = "fill the open network form's plain fields and press Connect"
    ANSWER_CREDENTIAL = "answer the current secret question through the masked credential wire"
    RELOAD_GENERATION = "stage and activate or reject a desktop generation while mounted"
    NOTEPAD_SAVE_AS = "type into Notepad and save through File Explorer's question onto the mount"
    FOCUS_WINDOW = "walk the window switcher until an owned window holds the keyboard"
    LEAVE_NETWORK_PANEL = "move the pointer off the owned network panel so its pending refresh applies"


@dataclass(frozen=True)
class DisplaySshfs:
    session: SshfsSession


@dataclass(frozen=True)
class FocusWindow:
    """Returns keyboard focus to an owned window because keys and shortcuts only reach the focused
    window, and the switcher walk has no ordinary surface operation.
    """

    session: SshfsSession
    window: WindowRef


@dataclass(frozen=True)
class ConnectForm:
    """Completes the open form and presses Connect (typed server or picked host); because form
    fields expose no value, completion checks the service listing the matching name, server, and
    folder.
    """

    session: SshfsSession
    window: WindowRef
    name: str
    #: Typed into the SSH server field when no host is picked.
    server: str = ""
    #: A configured alias to pick from the host page, after refreshing it.
    host: str = ""
    #: Empty selects the SSH account home; a path is typed into Remote folder.
    folder: str = ""


@dataclass(frozen=True)
class AnswerCredential:
    session: SshfsSession
    window: WindowRef
    question: SshfsQuestion
    credential: SshfsCredential




@dataclass(frozen=True)
class ReloadGeneration:
    session: SshfsSession
    outcome: SshfsReload


@dataclass(frozen=True)
class NotepadSaveAs:
    session: SshfsSession
    window: WindowRef
    text: str
    file_name: str
    target_name: str


class SshfsFixtures(Protocol):
    """No command strings, arbitrary paths, socket budgets, input transport or callbacks."""

    def prepare(self, *, deadline: Deadline) -> SshfsSession: ...

    def await_service(self, session: SshfsSession, *, deadline: Deadline) -> None: ...

    def restart_session(self, session: SshfsSession, *, deadline: Deadline) -> None: ...

    def launch_early_terminal(self, session: SshfsSession, *, deadline: Deadline) -> WindowRef: ...

    def launch_explorer(self, session: SshfsSession, *, deadline: Deadline) -> WindowRef: ...

    def launch_notepad(self, session: SshfsSession, *, deadline: Deadline) -> WindowRef: ...

    def closed_window(self, window: WindowRef, *, deadline: Deadline) -> None: ...

    def open_terminal_here(self, window: WindowRef, control: ControlRef,
                           connection: SshfsConnection, *, deadline: Deadline) -> WindowRef: ...

    def terminal_holds_directory(self, terminal: WindowRef, connection: SshfsConnection,
                                 *, deadline: Deadline) -> None: ...

    def start_directory_chooser(self, terminal: WindowRef, connection: SshfsConnection,
                                *, deadline: Deadline) -> SshfsChooser: ...
    def await_chooser_settled(self, chooser: SshfsChooser, *, deadline: Deadline) -> None: ...

    # --- Owned service operations (the fixture client, never the UI). ---
    def hosts(self, session: SshfsSession, *, deadline: Deadline) -> tuple[str, ...]: ...

    def assert_passive(self, session: SshfsSession, *, deadline: Deadline) -> None: ...

    def save(self, connection: SshfsConnection, server: str, folder: str, *,
             connect: bool, read_only: bool = False, on_session_start: bool = False,
             deadline: Deadline) -> None: ...

    def service_disconnect(self, location_id: str, *, deadline: Deadline) -> None: ...

    def service_connect(self, location_id: str, *, deadline: Deadline) -> None: ...

    def forget(self, location_id: str, *, expect_refused: bool = False,
               deadline: Deadline) -> None: ...

    def await_state(self, location_id: str, state: SshfsConnectionState, *,
                    deadline: Deadline) -> SshfsConnection: ...

    def await_question(self, location_id: str, *, deadline: Deadline) -> SshfsQuestion: ...

    def assert_no_question(self, location_id: str, *, deadline: Deadline) -> None: ...

    def refusal(self, location_id: str, refusal: SshfsRefusal, *, deadline: Deadline) -> ReceiverRef: ...

    def bind_mount(self, location_id: str, *, deadline: Deadline) -> SshfsConnection: ...

    def mount_reused(self, location_id: str, connection: SshfsConnection, *,
                     deadline: Deadline) -> None: ...

    def mount_replaced(self, location_id: str, connection: SshfsConnection, *,
                       deadline: Deadline) -> SshfsConnection: ...

    def mount_absent(self, location_id: str, *, deadline: Deadline) -> None: ...

    def kill_helper(self, location_id: str, *, deadline: Deadline) -> None: ...

    def assert_new_helper(self, location_id: str, *, deadline: Deadline) -> None: ...

    def effect(self, effect: SshfsEffect, *, deadline: Deadline) -> ReceiverRef: ...

    def early_terminal(self, check: SshfsNamespaceCheck, connection: SshfsConnection,
                       *, deadline: Deadline) -> None: ...

    def notice_mentions(self, window: WindowRef, notice: SshfsNotice, *, deadline: Deadline) -> None: ...

    def attention_mentions(self, window: WindowRef, notice: SshfsNotice, *, deadline: Deadline) -> None: ...

    def prepare_copy_source(self, session: SshfsSession, *, deadline: Deadline) -> None: ...

    def prepare_drag_source(self, session: SshfsSession, *, deadline: Deadline) -> None: ...

    def prepare_rename_target(self, connection: SshfsConnection, *, deadline: Deadline) -> None: ...

    def prepare_remote_alias(self, session: SshfsSession, connection: SshfsConnection,
                             *, deadline: Deadline) -> str: ...

    def prepare_transfer(self, session: SshfsSession, *, deadline: Deadline) -> None: ...

    def plant_foreign_mount(self, session: SshfsSession, connection: SshfsConnection,
                            *, deadline: Deadline) -> SshfsConnection: ...

    def remove_foreign_mount(self, session: SshfsSession, *, deadline: Deadline) -> None: ...

    def hold_remote_handle(self, connection: SshfsConnection, *, deadline: Deadline) -> None: ...

    def release_remote_handle(self, session: SshfsSession, *, deadline: Deadline) -> None: ...

    def arm_transfer_fault(self, session: SshfsSession, fault: SshfsFault,
                           *, deadline: Deadline) -> ReceiverRef: ...

    def complete_transfer_fault(self, session: SshfsSession, *, deadline: Deadline) -> None: ...

    def resume_transfer_fault(self, session: SshfsSession, *, deadline: Deadline) -> None: ...

    def restart_primary_server(self, session: SshfsSession, *, deadline: Deadline) -> None: ...

    def remove_partial(self, session: SshfsSession, *, deadline: Deadline) -> None: ...

    def no_replay(self, session: SshfsSession, connection: SshfsConnection, *, deadline: Deadline) -> None: ...

    def capture_failure(self, error: BaseException, *, deadline: Deadline) -> None: ...
