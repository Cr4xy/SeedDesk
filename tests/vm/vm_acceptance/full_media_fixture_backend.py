"""Runner-only media-hardware fixture owner. Borrows the original terminal (keeping it usable for
reload/shutdown) while owning audio/Pulse cleanup; recorder custody reserves two alias restorations,
requires encoded progress and normal capture/save before restore, and remains with the broker until
guest teardown if unresolved.
"""
from __future__ import annotations

import uuid

from .audio_source import AudioSource
from .fixture_backend import GuestFixtureBackend, capture_failure_diagnostics, raise_cleanup_failures
from .performance_record import verify_performance_record
from .interactive import semantic_ui_inventory
from .journal import journal_events
from .operation import operation_scope
from .visual import settle_frame
from .wayland import verify_a_render_device_decision_was_recorded
from .explicit_synchronisation import (
    verify_clients_can_say_when_a_buffer_is_drawn,
    verify_x_servers_take_the_explicit_synchronisation_path,
)
from .session_devices import (
    SyntheticUsbHid,
    verify_input_is_followed_apart_from_rendering,
    verify_the_desktop_opens_no_hid_device_it_was_not_told_to,
    verify_the_desktop_user_can_open_the_sound_devices,
)

from .full_media_fixtures import AudioPlayback
from .full_media_recording import InstalledRecordings


class GuestMediaHardwareFixtures(GuestFixtureBackend):
    """Media-hardware guest fixture owner: operation_scope enforces generous per-phase transport
    stall deadlines while shared helpers keep their own observation budgets. Must invoke guest.ssh
    only through those shared helpers.
    """

    def __init__(self, guest, bridge=None, observations=None):
        self._init_backend(guest, bridge, observations)
        self._terminal = None
        self._audio = None
        self._hid = None
        self._recordings = None


    def bind_terminal(self, terminal, *, deadline):
        self.require_active()
        deadline.check("binding the original media terminal")
        if self._terminal is not None or self._bridge is None:
            raise RuntimeError("media needs the original borrowed terminal exactly once")
        terminal.instance.check(self._guest)
        if self._bridge.terminal_custody_record(terminal).terminal != terminal:
            raise RuntimeError("media received different terminal custody")
        self._terminal = terminal

    def start_synthetic_playback(self, *, deadline):
        self.require_active()
        if self._terminal is None or self._audio is not None:
            raise RuntimeError("audio startup requires its borrowed terminal and one unused allocation")
        allocation = uuid.uuid4().hex
        # SSH and the retained application share home, while the application
        # deliberately sees its session's private /tmp.
        self._audio = AudioSource.allocate(self._guest, self._terminal.instance,
            "/home/seedtest/.seeddesk-media-audio-" + allocation, allocation)
        with operation_scope(deadline, guest=self._guest):
            self._audio.start(self._bridge, deadline, borrowed_terminal=self._terminal)
        return AudioPlayback(allocation)

    def audio_source(self, playback):
        self.require_active()
        if type(playback) is not AudioPlayback or self._audio is None or playback.allocation != self._audio.allocation:
            raise RuntimeError("the playback reference belongs to another audio allocation")
        return self._audio

    def private_source_names(self):
        self.require_active()
        if self._audio is None or self._audio.last is None or self._audio.last["current"] is None:
            raise RuntimeError("the audio source identities have not been admitted")
        sink, microphone = self._audio.last["current"]
        return microphone, sink + ".monitor"

    def prepare_recordings(self, deadline):
        self.require_active()
        if self._terminal is None or self._recordings is not None:
            raise RuntimeError("installed recordings require the borrowed terminal and one unused admission")
        # Retain restoration custody before the first registry mutation.
        self._recordings = InstalledRecordings(self._guest, self._terminal.instance.session)
        self._recordings.activate(deadline)

    def recordings(self):
        self.require_active()
        if self._recordings is None:
            raise RuntimeError("the installed recorder artifact was not admitted")
        return self._recordings

    def finish_recordings(self, deadline):
        self.recordings().restore(deadline)
        # Retire synthetic tones right after the last recording finishes under this operation's
        # deadline, before dependent-cleanup shares split the budget; a failure keeps the actor's
        # original restoration custody intact.
        if self._audio is not None:
            self._audio.retire(deadline)

    def require_active(self):
        self._token.check()
        if self._retired:
            raise RuntimeError("the media fixture has already retired")


    def check_input_followed(self, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            verify_input_is_followed_apart_from_rendering(self._guest)

    def check_render_device(self, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            verify_a_render_device_decision_was_recorded(self._guest)
            journal = self._guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
            policy = journal_events(journal, "gpu_policy")
            rendering = journal_events(journal, "compositor_gpu_selected")
            if not policy or policy[-1].get("policy") != "render-throughput":
                raise AssertionError("the desktop did not establish its rendering-throughput GPU policy")
            if not rendering or any("render" not in record or "scanout" not in record for record in rendering):
                raise AssertionError("the desktop did not identify rendering separately from display scanout")

    def check_buffer_draw(self, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            verify_clients_can_say_when_a_buffer_is_drawn(self._guest)

    def open_sound_devices(self, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            verify_the_desktop_user_can_open_the_sound_devices(self._guest)

    def check_no_untold_hid_device(self, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            verify_the_desktop_opens_no_hid_device_it_was_not_told_to(self._guest)

    def check_namespaced_hid_grant(self, *, deadline):
        self.require_active()
        if self._hid is not None:
            raise RuntimeError("the synthetic HID fixture was already allocated")
        self._hid = SyntheticUsbHid(self._guest)
        self._hid.verify(deadline)

    def check_performance_record(self, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            verify_performance_record(self._guest)

    def check_explicit_synchronisation(self, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            verify_x_servers_take_the_explicit_synchronisation_path(self._guest)


    def capture_failure(self, error, *, deadline):
        """Retain a pre-cleanup frame and the visible UI inventory before teardown."""
        self._token.check()
        capture_failure_diagnostics(
            self._guest, error, deadline,
            diagnostics_file="media-hardware-diagnostics.json",
            frame_prefix="media-hardware-failure-before-cleanup",
            ui_file="media-hardware-failure-ui.json",
            capture_frame=settle_frame,
            capture_ui=semantic_ui_inventory,
        )

    def retire_dependents(self, *, deadline):
        self._token.check()
        deadline.check("retiring media-hardware dependent resources")
        errors = []
        if self._recordings is not None:
            try:
                self._recordings.require_retired()
            except BaseException as error:
                errors.append(error)
        if self._audio is not None:
            try:
                with operation_scope(deadline, guest=self._guest):
                    self._audio.retire(deadline)
            except BaseException as error:
                errors.append(error)
        if self._hid is not None:
            try:
                self._hid.retire(deadline)
            except BaseException as error:
                errors.append(error)
        raise_cleanup_failures(errors)

    def restore_resources(self, *, deadline):
        self._check_not_retired("the media-hardware fixture was already retired")
        self._token.check()
        deadline.check("restoring media-hardware resources")
        if self._recordings is not None:
            self._recordings.restore(deadline)
        if self._audio is not None and not self._audio.resources_ended:
            raise RuntimeError("the media audio defaults/modules have not been proved restored or ended")
        self._retired = True
