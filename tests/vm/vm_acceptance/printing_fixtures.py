"""Finite printing allocations, observations and control-plane capabilities.

Ordinary printing code receives no Guest, process signal, command or path
writer. Each client, queue and document belongs to the disposable fixture.
"""
from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
from typing import Protocol

from .operation import Deadline
from .ui_outcomes import ControlRef, ReceiverRef, WindowRef


class PrintingApp(Enum):
    CONTROL = ("settings", "Settings")
    TERMINAL = ("seedterm", "SeedTerm")


class PrintRequest(Enum):
    PREPARED = "prepared"
    DIRECT = "direct"
    REFUSED = "refused"
    CLOSED = "closed"
    CANCELLED = "cancelled"
    ABANDONED = "abandoned"
    INVALID_DOCUMENT = "invalid-document"
    INVALID_PARENT = "invalid-parent"
    LOCKED = "locked"
    GTK = "gtk"


class PrintStatus(Enum):
    ADDED = "Printer added to the system"
    DETAILS = "Accepted document formats:"
    DEFAULT = "Your default printer and preferences were saved"
    CANCELLED = "accepted the cancellation"
    STOPPED = "Queue stopped"
    UNAVAILABLE = "Printing is unavailable"


@dataclass(frozen=True)
class PrintingFiles:
    allocation: str
    queue: str
    address: str


@dataclass(frozen=True)
class PrintClient:
    receiver: ReceiverRef
    terminal: WindowRef
    request: PrintRequest
    title: str


@dataclass(frozen=True)
class PrintDialog:
    client: PrintClient
    output: ControlRef
    dialog: ControlRef
    approve: ControlRef
    cancel: ControlRef
    identity: str
    document_label: str


@dataclass(frozen=True)
class PrintJob:
    client: PrintClient
    number: int


@dataclass(frozen=True)
class DiscoveredPrinter:
    control: ControlRef
    label: str


class PrintingFixtures(Protocol):
    def prepare(self, *, deadline: Deadline) -> PrintingFiles: ...
    def launch(self, app: PrintingApp, *, deadline: Deadline) -> WindowRef: ...
    def await_printers(self, window: WindowRef, *, deadline: Deadline) -> None: ...
    def allocate_client(self, terminal: WindowRef, request: PrintRequest,
                        *, deadline: Deadline) -> PrintClient: ...
    def release_client(self, client: PrintClient, *, deadline: Deadline) -> None: ...
    def dialog(self, client: PrintClient, *, deadline: Deadline) -> PrintDialog: ...
    def accepted_job(self, client: PrintClient, *, deadline: Deadline) -> PrintJob: ...
    def discovered_printer(self, window: WindowRef, *, deadline: Deadline) -> DiscoveredPrinter: ...
    def queue_control(self, window: WindowRef, *, deadline: Deadline) -> ControlRef: ...
    def assert_status(self, window: WindowRef, status: PrintStatus, *, deadline: Deadline) -> None: ...
    def assert_no_queues(self, *, deadline: Deadline) -> None: ...
    def assert_user_default(self, *, deadline: Deadline) -> None: ...
    def assert_options(self, job: PrintJob, *, deadline: Deadline) -> None: ...
    def complete_delivery(self, job: PrintJob, *, deadline: Deadline) -> None: ...
    def assert_gtk_document(self, job: PrintJob, *, deadline: Deadline) -> None: ...
    def assert_only_job(self, job: PrintJob, *, deadline: Deadline) -> None: ...
    def assert_painted(self, window: WindowRef, *, deadline: Deadline) -> None: ...
    def finish_callers(self, terminal: WindowRef, *, deadline: Deadline) -> None: ...
    def closed_window(self, window: WindowRef, *, deadline: Deadline) -> None: ...
