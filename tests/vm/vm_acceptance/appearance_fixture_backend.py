from __future__ import annotations

from dataclasses import replace
import base64
import json
from pathlib import Path
import shlex
import uuid

from .appearance_fixtures import (
    AppearanceApp, AppearanceFiles, AppearanceFrame, AppearancePhase,
    AppearanceReload, AppearanceSnapshot, ScreenChoice, Toolkit, ToolkitReader, ToolkitSnapshot,
)
from .appearance_sources import ToolkitSource, read_record
from .application_operations import ApplicationInstance
from .fixture_backend import (
    GuestFixtureBackend, await_value as _await, capture_failure_notes, equal_json as _same_json,
    raise_cleanup_failures
)
from .interactive import semantic_ui_inventory
from .journal import journal_snapshot
from .launch import generation_application_arguments
from .operation import Deadline, StaleObservation, operation_scope
from .operation_executor import KeyChord
from .owned_process import launch_source
from .resource_identity import decode_resource
from .scheduling import DelayLane, sleep_for
from .semantic_operations import Navigator
from .ui_outcomes import ReceiverObservation, ReceiverRef, WindowGone, WindowRef, WindowState
from .visual import ppm_color_count, settle_frame
from .configuration import copy_installed_executable
import atomic_file


DIRECTORY = "/home/seedtest/.config/seeddesk/appearance"
# Retain the existing extra client interval until the adopted-client contract
# has its central native and installed-client qualification.
CLIENT_SETTLE_SECONDS = 1.0
DEFAULT_SNAPSHOT = {"schema": 1, "revision": 0, "preferences": {
    "accent": "original", "interface_font": "original", "monospace_font": "regular",
    "text_size": 100, "background": {"kind": "built_in"}, "outputs": {},
    "lock_background": {"kind": "desktop"},
}}

TYPOGRAPHY_SETTINGS = {
    "org.freedesktop.appearance": {"color-scheme": 1, "accent-color": [184 / 255, 157 / 255, 246 / 255]},
    "org.gnome.desktop.interface": {"font-name": "DejaVu Serif 10",
        "monospace-font-name": "DejaVu Sans Mono Bold 11", "text-scaling-factor": 1.3},
    "org.gnome.desktop.wm.preferences": {"button-layout": ":minimize,maximize,close"},
}


def _typography(snapshot):
    return {"schema": snapshot["schema"], "revision": snapshot["revision"],
            **{key: snapshot["preferences"][key] for key in (
                "accent", "interface_font", "monospace_font", "text_size")}}


class GuestAppearanceFixtures(GuestFixtureBackend):
    """Only the runner receives this owner; ordinary code gets its finite Protocol."""

    def __init__(self, guest, bridge, observations, executor, receivers):
        self._init_backend(guest, bridge, observations, executor, receivers, with_token=False, with_observer=True)
        self._allocation = uuid.uuid4().hex
        self._directory = "/home/seedtest/appearance-fixture-" + self._allocation
        self._files = AppearanceFiles(self._allocation, self._directory + "/background.ppm")
        self._original = None
        self._original_adopted = None
        self._adoption_session = None
        self._survivors = []
        self._survivor_builds = {}
        self._prepared = False
        self._windows = []
        self._readers = {}
        self._all_sources = {}
        self._snapshots = set()
        self._toolkit_snapshots = set()
        self._reload = None

    def _write(self, path, text):
        # Every fixture record is published completely; the allocation owns
        # its temporary sibling, so failure cannot expose a partial record.
        self._guest.ssh("printf %s " + shlex.quote(text) + " > " + shlex.quote(path + ".new")
                        + " && mv -- " + shlex.quote(path + ".new") + " " + shlex.quote(path))

    def _window(self, window, deadline, *, live=True):
        return self._require_owned_window(
            window, deadline, live=live,
            not_owned_message="the Appearance fixture did not allocate this window",
            closed_message="the allocated Appearance window has closed",
            check_native_when_closed=True,
        )

    def _reader(self, reader):
        if type(reader) is not ToolkitReader or reader not in self._readers:
            raise StaleObservation("the Appearance fixture did not allocate this toolkit reader")
        return self._readers[reader]

    def _snapshot(self, snapshot):
        if type(snapshot) is not AppearanceSnapshot or snapshot not in self._snapshots:
            raise StaleObservation("the appearance baseline was not observed by this fixture")
        return snapshot

    def prepare(self, *, deadline):
        with operation_scope(deadline, guest=self._guest) as deadline:
            if self._prepared:
                raise RuntimeError("the Appearance fixture was already prepared")
            # This is the generic private authentication prerequisite. It is
            # not an input experiment and never exposes the fixture credential.
            self._bridge.ensure_unlocked(deadline=deadline)
            self._original = read_record(self._guest, DIRECTORY + "/preferences.json", deadline)
            self._prepared = True
            self._pin_surviving_terminals(deadline)
            expected = json.loads(self._original) if self._original is not None else DEFAULT_SNAPSHOT
            self._original_adopted = _await(deadline, "the original adopted appearance", lambda:
                self._adopted(expected, deadline))
            self._guest.ssh("mkdir -- " + shlex.quote(self._directory))
            self._write(self._directory + "/gtk-reader.py",
                        Path(__file__).with_name("appearance_gtk.py").read_text(encoding="utf-8"))
            encoded = base64.b64encode(b"P6\n4 2\n255\n" + bytes([88, 24, 48]) * 8).decode("ascii")
            self._guest.ssh("printf %s " + shlex.quote(encoded) + " | base64 -d > "
                            + shlex.quote(self._files.background))
            return self._files

    def launch(self, app, *, deadline):
        if type(app) is not AppearanceApp:
            raise TypeError("Appearance can launch only its declared native applications")
        with operation_scope(deadline, guest=self._guest) as deadline:
            before = journal_snapshot(self._guest)
            identity, label = app.value
            instance = self._bridge.menu_entry(label, identity, True, deadline=deadline)
            self._bridge.require_native(instance, deadline=deadline)
            window = WindowRef(instance)
            # Retain the business subject; the runner armed acquisition at dispatch.
            self._windows.append(window)
            if instance.window is None or instance.client_process is None or not instance.focused:
                raise RuntimeError("the native launch has no focused window and bound client birth")
            _await(deadline, "the native launch's fresh client journal record", lambda:
                   True if instance.has_new_client_record(before, journal_snapshot(self._guest)) else None)
            return window

    def start_readers(self, terminal, toolkits, *, deadline):
        with operation_scope(deadline, guest=self._guest) as deadline:
            instance = self._window(terminal, deadline)
            if instance.application != "seedterm" or type(toolkits) is not tuple or not toolkits:
                raise TypeError("toolkit startup requires a declared set and its owned terminal")
            if any(type(kind) is not Toolkit for kind in toolkits) or len(set(toolkits)) != len(toolkits):
                raise TypeError("toolkit allocations must be distinct declared readers")
            if any(reader.toolkit in toolkits for reader in self._readers):
                raise ValueError("the toolkit reader has already been allocated")
            command, result = [], []
            for kind in toolkits:
                version, backend, name = kind.value
                nonce = uuid.uuid4().hex
                reference = ReceiverRef("appearance-gtk", name, nonce, "gtk-settings-v1",
                                        instance.observation, terminal)
                reader = ToolkitReader(kind, reference, terminal)
                source = ToolkitSource(self._guest, self._directory, nonce, reader)
                self._readers[reader] = source
                self._all_sources[reader] = source
                self._receivers.register(reference, lambda bound, reader=reader:
                                         self._reader_observation(reader, bound))
                # Source this finite script in the actual interactive Bash.
                # The background GTK children retain that Bash as their parent.
                args = ("/usr/bin/python3", self._directory + "/gtk-reader.py",
                        version, name, self._directory, nonce)
                self._write(source.startup_path, launch_source(args, nonce,
                    source.owner_path, source.release_path, seconds=deadline.remaining))
                command.append("APPEARANCE_SHELL_PID=$$ GDK_BACKEND=" + shlex.quote(backend)
                    + " python3 " + shlex.quote(source.startup_path)
                    + " >" + shlex.quote(source.path + ".log") + " 2>&1 &\n")
                result.append(reader)
            marker = self._directory + "/started-" + uuid.uuid4().hex
            command.append("printf started > " + shlex.quote(marker + ".new") + "\n"
                           + "mv -- " + shlex.quote(marker + ".new") + " " + shlex.quote(marker) + "\n")
            script = marker + ".sh"
            self._write(script, "".join(command))
            self._bridge.submit_terminal(terminal, ". " + shlex.quote(script), marker, deadline=deadline)
            # Acquire every held process before releasing any expensive GTK
            # initialization. Failure cleanup can retire each independently of
            # whether the first settings record was ever produced.
            for reader in result:
                self._readers[reader].owner.await_owner(deadline)
            for reader in result:
                self._readers[reader].owner.release(deadline)
            return tuple(result)

    def _reader_observation(self, reader, deadline):
        value = self._reader(reader).read(deadline)
        if value is None:
            return None
        # GTK's actual SettingChanged list is evidence, not a source sequence;
        # repeated samples carry sequence zero and no invented freshness.
        return ReceiverObservation(reader.receiver, 0, value)

    def reader_snapshot(self, reader, *, deadline):
        source = self._reader(reader)
        with operation_scope(deadline, guest=self._guest):
            value = _await(deadline, "the owned GTK settings", lambda: source.read(deadline))
            result = ToolkitSnapshot(reader, json.dumps(value, sort_keys=True))
            self._toolkit_snapshots.add(result)
            return result

    def reader_update(self, reader, baseline):
        source = self._reader(reader)
        if baseline not in self._toolkit_snapshots or baseline.reader != reader:
            raise StaleObservation("GTK update requires this reader's retained baseline")
        initial = baseline.data
        nonce = uuid.uuid4().hex
        reference = replace(reader.receiver, identity="typography-" + nonce, nonce=nonce)

        def read(deadline):
            value = source.read(deadline)
            if value is None:
                return None
            prior = initial["changes"]
            if not _same_json(value["changes"][:len(prior)], prior):
                raise StaleObservation("the GTK signal history no longer extends its retained baseline")
            fresh = value["changes"][len(prior):]
            expected = [[namespace, key, setting] for namespace, settings in TYPOGRAPHY_SETTINGS.items()
                        for key, setting in settings.items() if key not in {"color-scheme", "button-layout"}]
            updated = (value["dark"] == 1 and "DejaVu Serif" in value["font"]
                       and value["dpi"] > initial["dpi"] * 1.2
                       and _same_json(value["settings"], TYPOGRAPHY_SETTINGS)
                       and all(any(_same_json(change, actual) for actual in fresh)
                               for change in expected))
            return ReceiverObservation(reference, 0, {"updated": updated})

        return self._receivers.register(reference, read)

    def show_controls(self, reader, phase, *, deadline):
        if type(phase) is not AppearancePhase:
            raise TypeError("toolkit frame capture requires a declared Appearance phase")
        source = self._reader(reader)
        expected = {"window-minimize-symbolic", "window-maximize-symbolic", "window-close-symbolic"}
        with operation_scope(deadline, guest=self._guest):
            self._guest.ssh("touch -- " + shlex.quote(source.path + ".show"))
            value = _await(deadline, "visible GTK window controls", lambda:
                self._visible_controls(source, expected, deadline))
            label = "appearance-" + phase.value + "-" + reader.toolkit.value[2] + "-controls"
            atomic_file.write_text(self._guest.work / (label + ".json"), json.dumps(value), encoding="utf-8")
            settle_frame(self._guest, label, lambda _: True, deadline_seconds=deadline.remaining)

    @staticmethod
    def _visible_controls(source, expected, deadline):
        value = source.read(deadline)
        return value if (value is not None and value["window_visible"]
            and expected <= set(value["buttons"])
            and value["decoration_layout"].endswith(":minimize,maximize,close")) else None

    def hide_controls(self, reader, *, deadline):
        source = self._reader(reader)
        with operation_scope(deadline, guest=self._guest):
            self._guest.ssh("rm -f -- " + shlex.quote(source.path + ".show"))
            _await(deadline, "the GTK header window to hide", lambda:
                True if (value := source.read(deadline)) is not None
                and value["window_visible"] is False else None)

    def snapshot(self, *, deadline):
        with operation_scope(deadline, guest=self._guest):
            text = read_record(self._guest, DIRECTORY + "/preferences.json", deadline)
            if text is None:
                result = AppearanceSnapshot(self._allocation, 0, "", present=False)
            else:
                value = json.loads(text)
                if (type(value) is not dict or type(value.get("schema")) is not int or value["schema"] != 1
                        or type(value.get("revision")) is not int
                        or value["revision"] < 0 or type(value.get("preferences")) is not dict):
                    raise ValueError("the durable appearance snapshot is malformed")
                result = AppearanceSnapshot(self._allocation, value["revision"], text)
            self._snapshots.add(result)
            return result

    def apply_outcome(self, window, previous, *, deadline):
        self._snapshot(previous)
        if type(window) is not WindowRef or window not in self._windows:
            raise StaleObservation("Apply requires the fixture's own Appearance window")
        if window.instance.application != "settings":
            raise ValueError("the durable Apply receiver belongs to Settings")
        with operation_scope(deadline, guest=self._guest):
            self._window(window, deadline)
            selector = replace(window.instance.selector("button", "Apply"),
                               control_id="appearance-apply")
            navigator = Navigator(lambda bound: semantic_ui_inventory(self._guest,
                within_seconds=bound.remaining), observation=window.instance.observation)
            draft = decode_resource(navigator.control(selector, deadline).get("value"))
            if draft is None or draft.namespace != "appearance.preferences":
                raise ValueError("Apply requires a complete public appearance draft")
            if draft.incarnation != str(previous.revision):
                raise StaleObservation("the Appearance draft was based on a different saved revision")
            expected = json.loads(draft.identity)
            if type(expected) is not dict:
                raise ValueError("the Appearance draft is not a preference document")
        nonce = uuid.uuid4().hex
        reference = ReceiverRef("appearance-preferences", nonce, nonce, "exact-durable-preferences-v1",
                                window.instance.observation, window)

        def read(deadline):
            self._window(window, deadline)
            value = self.snapshot(deadline=deadline)
            if value.revision < previous.revision:
                raise StaleObservation("the appearance preference revision regressed")
            if value.revision > previous.revision + 1 or (value.revision == previous.revision + 1
                    and not _same_json(value.preferences, expected)):
                raise StaleObservation("another preference change cannot complete this Apply")
            return ReceiverObservation(reference, value.revision, {
                "saved": value.present and value.revision == previous.revision + 1
                         and _same_json(value.preferences, expected)})

        return self._receivers.register(reference, read)

    def remove_original(self, files, *, deadline):
        if files != self._files:
            raise StaleObservation("the file removal belongs to another Appearance allocation")
        with operation_scope(deadline, guest=self._guest):
            self._guest.ssh("rm -- " + shlex.quote(files.background))

    def screen_choice(self, window, *, deadline):
        self._window(window, deadline)
        with operation_scope(deadline, guest=self._guest):
            desktop = self._observer.read(deadline)
            names = [output["name"] for output in desktop["outputs"]]
            if len(names) < 2 or len(set(names)) != len(names):
                raise RuntimeError("this case needs two distinctly named canonical outputs")
            # Each screen is found by its own identity rather than by the
            # words on its tile: those say the size of the screen, which is
            # what tells one from another on the glass and exactly what a
            # fixture must not depend on.
            controls = []
            for index in range(len(names)):
                selector = replace(window.instance.selector("button", "Screen"),
                                   control_id="appearance-screen-%d" % (index + 1))
                controls.append(self._observations.resolve_control(selector, deadline=deadline))
            return ScreenChoice(tuple(controls))

    def frame(self, expected, *, deadline):
        if type(expected) is not AppearanceFrame:
            raise TypeError("Appearance frames use the declared scanout assertions")
        frames = {
            AppearanceFrame.OWNED_BACKGROUND: (None, (88, 24, 48), 500),
            AppearanceFrame.APPLY_ALL_SECOND: (1, (88, 24, 48), 500),
            AppearanceFrame.INDEPENDENT_FIRST: (0, (88, 24, 48), 500),
            AppearanceFrame.INDEPENDENT_SECOND: (1, (18, 60, 72), 500),
            AppearanceFrame.LARGER_SERIF: (None, (88, 24, 48), 100),
            AppearanceFrame.CONTROL_LARGER_SERIF: (None, None, 0),
        }
        output, color, count = frames[expected]
        with operation_scope(deadline, guest=self._guest):
            if output is None:
                settle_frame(self._guest, "appearance-" + expected.value,
                    lambda frame: color is None or ppm_color_count(frame, color, tolerance=2) > count,
                    deadline_seconds=deadline.remaining)
            else:
                frame = self._guest.work / ("appearance-" + expected.value + ".ppm")

                def drawn():
                    self._guest.hmp(f"screendump {frame} display{output}")
                    return True if ppm_color_count(frame, color, tolerance=2) > count else None

                _await(deadline, "the chosen background on its output", drawn)

    def prepare_reload(self, *, deadline):
        if self._reload is not None:
            raise RuntimeError("the Appearance reload candidate was already allocated")
        with operation_scope(deadline, guest=self._guest):
            path = self._directory + "/reload"
            applications = generation_application_arguments("/opt/seeddesk/seeddesk-desktop",
                                                            self._guest.application_ids)
            self._guest.ssh(copy_installed_executable("/opt/seeddesk/seeddesk-desktop", path) + " && "
                f"printf appearance-reload >> {shlex.quote(path)} && "  # atomic-write: exempt staged by the seeddeskctl stage that runs after this append in the same && chain
                f"/opt/seeddesk/seeddeskctl stage --desktop {shlex.quote(path)} --renderer /opt/seeddesk/seeddesk-renderer {applications}")
            self._reload = AppearanceReload(uuid.uuid4().hex)
            return self._reload

    def resolve_reload(self, candidate):
        if type(candidate) is not AppearanceReload or candidate != self._reload:
            raise StaleObservation("the generation experiment has no owned staged candidate")
        return candidate

    def assert_saved(self, saved, deadline):
        self._snapshot(saved)
        current = self.snapshot(deadline=deadline)
        unchanged = (current.present == saved.present and
                     (not saved.present or _same_json(json.loads(current.text), json.loads(saved.text))))
        if not unchanged:
            raise RuntimeError("generation/session replacement lost the committed appearance")

    def assert_clients_current(self, *, deadline):
        with operation_scope(deadline, guest=self._guest):
            for window in self._windows:
                current = self._observer.refresh(window.instance, deadline)
                if current is None or current.client_process != window.instance.client_process:
                    raise StaleObservation("reload replaced an existing Appearance client")

    def closed_window(self, window, *, deadline):
        self._window(window, deadline, live=False)
        self._close_owned_window(window, deadline, still_mapped_message="the requested Appearance window is still mapped")

    def stop_reader(self, reader, *, deadline):
        source = self._reader(reader)
        with operation_scope(deadline, guest=self._guest):
            self._guest.ssh("touch -- " + shlex.quote(source.path + ".stop"))
            _await(deadline, "the owned GTK loop and process to finish", lambda:
                   True if source.finished(deadline) else None)

    def close_focused_client(self, *, deadline):
        with operation_scope(deadline, guest=self._guest):
            window = _await(deadline, "an owned focused client after the preceding close", lambda:
                            self._focused_client(deadline))
            if window is False:
                return False
            self._executor.perform(KeyChord(window, ("alt", "f4")), WindowGone(window),
                requires=WindowState(window, mapped=True, focused=True), deadline=deadline)
            return True

    def _focused_client(self, deadline):
        # One validated canonical snapshot supplies every owned incarnation and
        # its focus. A close may unmap before assigning successor focus.
        snapshot = self._observer.read(deadline)
        current = {window: self._observer.from_snapshot(window.instance, snapshot)
                   for window in self._windows}
        mapped = {window for window, instance in current.items() if instance is not None}
        if not mapped:
            return False
        focused = [item for item in snapshot["windows"]
                   if item.get("mapped") is True and item.get("focused") is True]
        if not focused:
            return None
        owned = {window.instance.window: window for window in mapped}
        if len(focused) != 1 or focused[0]["id"] not in owned:
            raise RuntimeError("Appearance cleanup reached a window it did not open")
        return owned[focused[0]["id"]]

    def await_clients_gone(self, *, deadline):
        with operation_scope(deadline, guest=self._guest):
            for window in self._windows:
                self._bridge.await_native_exit(window.instance, deadline=deadline)
            self._windows.clear()

    def capture_failure(self, failure, *, deadline):
        """Called by the runner before restoration, without reviving expiry."""
        def capture_preferences():
            value = self.snapshot(deadline=deadline)
            atomic_file.write_text(self._guest.work / "appearance-failure-preferences.json",
                json.dumps({"present": value.present, "text": value.text}), encoding="utf-8")

        with operation_scope(deadline, guest=self._guest):
            capture_failure_notes(failure, (
                ("frame", lambda: settle_frame(self._guest, "appearance-failure-before-cleanup",
                    lambda _: True, deadline_seconds=deadline.remaining)),
                ("ui", lambda: self._capture_inventory(deadline)),
                ("preferences", capture_preferences),
                ("toolkits", self._capture_toolkits),
            ), format_note=lambda name, error: f"Appearance failure {name} was unavailable: {error}")

    def _capture_inventory(self, deadline):
        inventory = semantic_ui_inventory(self._guest, within_seconds=deadline.remaining)
        windows = {window.instance.window for window in self._windows}
        evidence = {"observation_metadata": {key: value for key, value in inventory.items() if key != "sources"},
            "participating_windows": sorted(windows),
            "appearance_sources": [source for source in inventory.get("sources", [])
                if source.get("application_id") == "settings" and source.get("window") in windows]}
        atomic_file.write_text(self._guest.work / "appearance-failure-ui.json", json.dumps(evidence), encoding="utf-8")

    def _capture_toolkits(self):
        for reader, source in self._all_sources.items():
            for suffix in ("json", "log"):
                result = self._guest.ssh("tail -c 65536 -- " + shlex.quote(source.path + "." + suffix), check=False)
                atomic_file.write_text(self._guest.work / ("appearance-" + reader.toolkit.value[2] + "." + suffix),
                    result.stdout, encoding="utf-8")

    def retire_dependents(self, *, deadline):
        """Retire GTK children while their verified native parents still exist."""
        failures = []
        with operation_scope(deadline, guest=self._guest):
            for reader, source in self._all_sources.items():
                if reader in self._readers:
                    try:
                        source.terminate(deadline)
                    except Exception as error:
                        failures.append(error)
        raise_cleanup_failures(failures, summary="Appearance dependent retirement encountered failures")

    def restore_resources(self, *, deadline):
        """Restore preferences only after all native dependents and writers retire
        (require_native_retired), verifying pre-existing SeedTerm Client snapshots and released
        typography holds while leaving borrowed clients intact.
        """
        if self._prepared:
            self._bridge.require_native_retired()
            with operation_scope(deadline, guest=self._guest):
                path = DIRECTORY + "/preferences.json"
                current = read_record(self._guest, path, deadline)
                if self._original is None:
                    self._guest.ssh("rm -f -- " + shlex.quote(path))
                else:
                    self._write(path, self._original)
                expected = self._original_adopted
                if expected is None:
                    expected = json.loads(self._original) if self._original is not None else DEFAULT_SNAPSHOT
                _await(deadline, "the restored Client snapshot and released typography targets", lambda:
                    self._adopted(expected, deadline))
                if current != self._original:
                    sleep_for(CLIENT_SETTLE_SECONDS, lane=DelayLane.OBSERVATION, deadline=deadline)

    def _pin_surviving_terminals(self, deadline):
        """Borrow every existing terminal as evidence, without lifecycle authority."""
        desktop = self._observer.read(deadline)
        launches = {launch["serial"]: launch for launch in desktop["launches"]}
        for window in desktop["windows"]:
            if window.get("application_id") != "seedterm" or window.get("mapped") is not True:
                continue
            launch = launches.get(window.get("launch_serial"))
            client = self._observer.process(window, field="client_process")
            if launch is None or client is None:
                raise StaleObservation("a surviving terminal has no retained launch and client birth")
            instance = ApplicationInstance("seedterm", desktop["session_id"], launch["serial"],
                self._observer.process(launch), window["id"], self._observer.observation,
                self._observer.rectangle(window), window.get("focused") is True, client)
            self._survivors.append(WindowRef(instance))

    def _terminals_adopted(self, expected, desktop, inventory):
        for window in self._survivors:
            current = self._observer.from_snapshot(window.instance, desktop)
            if (current is None or current.client_process != window.instance.client_process
                    or current.process != window.instance.process):
                raise StaleObservation("appearance restoration lost a surviving terminal incarnation")
            sources = [source for source in inventory.get("sources", [])
                       if source.get("application_id") == "seedterm"
                       and source.get("window") == window.instance.window]
            if len(sources) > 1:
                raise ValueError("a surviving terminal has duplicate inventory providers")
            if not sources or sources[0].get("status") != "complete" or sources[0].get("nodes_complete") is not True:
                return False
            source = sources[0]
            build = source.get("build_id")
            if not isinstance(build, str) or not build:
                raise ValueError("a surviving terminal inventory has no build identity")
            before = self._survivor_builds.setdefault(window, build)
            if before != build:
                raise StaleObservation("a surviving terminal's inventory provider was replaced")
            nodes = source.get("nodes", [])
            selected = [node for node in nodes if node.get("role") == "terminal"
                        and node.get("control_id") == "seedterm-appearance"]
            if len(selected) > 1:
                raise ValueError("a surviving terminal has duplicate appearance resources")
            if not selected:
                return False
            node = selected[0]
            parent = node.get("parent")
            if (type(parent) is not int or not 0 <= parent < nodes.index(node)
                    or nodes[parent].get("role") != "window"):
                raise ValueError("terminal appearance is not bound to its existing window")
            value = decode_resource(node.get("value"))
            if value is None:
                return False
            if value.namespace != "appearance.typography" or value.incarnation not in {"settled", "settling"}:
                raise ValueError("terminal appearance has an unsupported resource schema")
            if (not _same_json(json.loads(value.identity), _typography(expected))
                    or value.incarnation != "settled"
                    or node.get("interaction", {}).get("enabled") is not True):
                return False
        return True

    def _adopted(self, expected, deadline):
        desktop = self._observer.read(deadline)
        session = desktop.get("session_id")
        if not isinstance(session, str) or not session:
            raise ValueError("appearance adoption has no canonical session")
        if self._adoption_session is None:
            self._adoption_session = session
        elif session != self._adoption_session:
            raise StaleObservation("appearance restoration crossed into another desktop session")
        outputs = desktop.get("outputs")
        if not isinstance(outputs, list) or not outputs:
            raise ValueError("appearance adoption has no canonical outputs")
        inventory = semantic_ui_inventory(self._guest, within_seconds=deadline.remaining)
        if inventory.get("session_id") != session:
            raise StaleObservation("appearance inventory belongs to another desktop session")
        sources = [source for source in inventory.get("sources", [])
                   if source.get("application_id") == "seeddesk-desktop" and source.get("window") is None
                   and source.get("status") == "complete"]
        if len(sources) > 1:
            raise ValueError("appearance adoption has duplicate generation providers")
        if not sources:
            return None
        nodes = sources[0].get("nodes", [])
        for index in range(len(outputs)):
            name = outputs[index].get("name")
            if type(name) is not str or not name or sum(output.get("name") == name for output in outputs) != 1:
                raise ValueError("appearance adoption requires distinct canonical output names")
            selected = [node for node in nodes if (node.get("role"), node.get("control_id")) in {
                ("background", "appearance-background-%d" % (index + 1)),
                ("overlay", "appearance-lock-background-%d" % (index + 1)),
            }]
            if len(selected) > 1:
                raise ValueError("appearance adoption has duplicate output resources")
            if not selected:
                return None
            node = selected[0]
            parent = node.get("parent")
            if (type(parent) is not int or not 0 <= parent < nodes.index(node)
                    or nodes[parent].get("role") != "output"
                    or nodes[parent].get("control_id") != "output:" + name):
                raise ValueError("appearance adoption is not bound to its exact output parent")
            value = decode_resource(node.get("value"))
            if value is None:
                return None
            if value.namespace != "appearance.adopted" or value.incarnation not in {"settled", "settling"}:
                raise ValueError("appearance adoption has an unsupported resource schema")
            if not _same_json(json.loads(value.identity), expected) or value.incarnation != "settled":
                return None
        if not self._terminals_adopted(expected, desktop, inventory):
            return None
        return json.loads(json.dumps(expected))
