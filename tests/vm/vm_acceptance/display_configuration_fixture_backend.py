"""Runner-only owner of the disposable display session, privileged reads (layout probe, store,
observe-desktop), screendumps, and post-stop store restoration; physical input (wizard, driver
faults, touch) belongs to sibling experiments.
"""
from __future__ import annotations

import base64
import json
import shlex
import struct
import uuid

from .application_operations import ApplicationObserver
from .display_configuration_fixtures import (
    DisplayFault, MirrorFrame, OutputRecord, PreparedDisplay, PublicLayout, StoredDisplay,
    StoredState, WindowIdentities,
)
from .fixture_backend import GuestFixtureBackend, await_value, raise_cleanup_failures
from .interactive import semantic_ui_inventory
from .display_color_reference import expected_pixel, monitor_profiles
from .display_configuration_observations import (
    require_color_custody, window_color_identity, display_pci_addresses, current_color_frame, _shell,
)
from .journal import journal_snapshot, screen_captures
from .frame_observation import _completed, OutputFrameObserver
from .launch import launch_command
from .operation import StaleObservation, operation_scope
from .parallel_login import await_parallel_login_active
from .pointer import latest_wayland_socket
from .visual import ppm_image
from .visual_constants import (
    DESKTOP_STATE_PATH, MENU_BAR_COLOR, POPUP_PROBE_ENTRY_PATH, POPUP_PROBE_STATE_DIRECTORY,
    TRUSTED_CONTROLLER_PATH,
)
import atomic_file


# Match the broker store's one-MiB file bound. Only a positively observed
# missing file is absence; permission, type, parse and read errors remain
# failures. The program takes its path from argv, so it borrows no host name.
_READ_STORE = r'''
import json, os, stat, sys
try:
    descriptor = os.open(sys.argv[1], os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
except FileNotFoundError:
    print(json.dumps({"exists": False, "document": None}))
else:
    with os.fdopen(descriptor, "rb") as stream:
        if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
            raise RuntimeError("the desktop store is not a regular file")
        raw = stream.read(1024 * 1024 + 1)
        if len(raw) > 1024 * 1024:
            raise RuntimeError("the desktop store exceeds its broker bound")
        document = json.loads(raw)
        if type(document) is not dict:
            raise RuntimeError("the desktop store has no complete object")
        print(json.dumps({"exists": True, "document": document}))
'''

_BACKUP_STORE = r'''
import base64, json, os, stat, sys
try:
    fd = os.open(sys.argv[1], os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
except FileNotFoundError:
    print(json.dumps({"exists": False, "bytes": None}))
else:
    with os.fdopen(fd, "rb") as stream:
        if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
            raise RuntimeError("the original desktop store is not a regular file")
        raw = stream.read(1024 * 1024 + 1)
        if len(raw) > 1024 * 1024:
            raise RuntimeError("the original desktop store exceeds its broker bound")
        print(json.dumps({"exists": True, "bytes": base64.b64encode(raw).decode("ascii")}))
'''

# Linux DRM_MODE_GETCRTC reads the kernel's active mode. The exact device and
# CRTC come from that output's real page-flip completion, not enumeration order.
# This program runs only in the disposable guest; it never opens a host device.
_READ_CRTCS = r'''
import fcntl, json, os, pathlib, stat, struct, sys
result = []
for output in json.loads(sys.argv[1]):
    device, crtc = output["device"], output["crtc"]
    uevent = pathlib.Path(f"/sys/dev/char/{os.major(device)}:{os.minor(device)}/uevent").read_text()
    name = dict(line.split("=", 1) for line in uevent.splitlines() if "=" in line)["DEVNAME"]
    if not name.startswith("dri/card") or "/" in name[4:]:
        raise RuntimeError("the completed output does not name a DRM card")
    fd = os.open("/dev/" + name, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
    try:
        status = os.fstat(fd)
        if not stat.S_ISCHR(status.st_mode) or status.st_rdev != device:
            raise RuntimeError("the completed output's DRM device was replaced")
        request = bytearray(104)
        struct.pack_into("=I", request, 12, crtc)
        fcntl.ioctl(fd, 0xc06864a1, request, True)
        if struct.unpack_from("=I", request, 32)[0] != 1:
            raise RuntimeError("the completed output has no active kernel mode")
        mode = struct.unpack_from("=I10HIII32s", request, 36)
        refresh = (mode[0] * 1_000_000 // mode[4] + mode[9] // 2) // mode[9]
        if mode[12] & (1 << 4):
            refresh *= 2
        if mode[12] & (1 << 5):
            refresh //= 2
        if mode[10] > 1:
            refresh //= mode[10]
        # Exact timing bytes exclude the descriptive type/name fields.
        result.append({"name": output["name"], "device": device, "crtc": crtc,
                       "width": mode[1], "height": mode[6], "refresh_mhz": refresh,
                       "timing": request[36:68].hex()})
    finally:
        os.close(fd)
print(json.dumps(result))
'''

# Cross-check the completed KMS object with sysfs and the emulator's actual
# qdev/PCI binding. The EDID's full bytes (all declared blocks) identify a
# persistable synthetic monitor; an absent/invalid EDID is a capability gap.
_READ_MONITORS = r'''
import hashlib, json, os, pathlib, re, sys
rows, addresses = json.loads(sys.argv[1]), json.loads(sys.argv[2])
result = {}
for row in rows:
    card = pathlib.Path('/sys/dev/char') / f'{os.major(row["device"])}:{os.minor(row["device"])}'
    name = dict(line.split('=', 1) for line in (card/'uevent').read_text().splitlines() if '=' in line)['DEVNAME']
    if not re.fullmatch(r'dri/card[0-9]+', name):
        raise RuntimeError('the completed device is not a DRM card')
    root = pathlib.Path('/sys/class/drm') / pathlib.Path(name).name
    matches = [path for path in root.parent.glob(root.name+'-*')
               if int((path/'connector_id').read_text()) == row['connector']]
    if len(matches) != 1 or matches[0].name != row['name']:
        raise RuntimeError('the completed connector differs from the sysfs output identity')
    connector = matches[0]
    if (connector/'status').read_text().strip() != 'connected':
        raise RuntimeError('the completed connector disconnected')
    with (connector/'edid').open('rb') as stream:
        edid = stream.read(32769)
    if (not 128 <= len(edid) <= 32768 or len(edid) != (edid[126]+1)*128
            or edid[:8] != bytes([0,255,255,255,255,255,255,0])
            or any(sum(edid[i:i+128]) % 256 for i in range(0, len(edid), 128))
            or edid[18] != 1 or edid[19] > 4):
        raise RuntimeError('SDR profile/VT checks need a known stable EDID; this connector has none')
    manufacturer = int.from_bytes(edid[8:10], 'big')
    if manufacturer & 0x8000 or any(not 1 <= (manufacturer >> shift)&31 <= 26 for shift in (10,5,0)):
        raise RuntimeError('SDR profile/VT checks need a valid EDID manufacturer')
    ancestors = {path.name for path in (root/'device').resolve().parents} | {(root/'device').resolve().name}
    heads = [head for head, address in addresses.items() if address in ancestors]
    if len(heads) != 1:
        raise RuntimeError('the completed output has no exact emulator PCI display binding')
    result[row['name']] = dict(head=heads[0], fingerprint=hashlib.sha256(edid).hexdigest(),
                               device=row['device'], connector=row['connector'])
if len(result) != 2 or len({row['head'] for row in result.values()}) != 2:
    raise RuntimeError('the SDR witness does not cover both physical emulator displays')
print(json.dumps(result))
'''

_SEED_COLOR = r'''
import base64, hashlib, json, os, pathlib, stat, sys
store, root, receipt, settings = sys.argv[1:]
root, receipt = pathlib.Path(root), pathlib.Path(receipt)
settings = json.loads(settings)
root.mkdir(parents=True, exist_ok=True)
assets = list(root.glob('*.icc'))
if len(assets) > 6 or any(not path.is_file() or path.stat().st_size > 4*1024*1024 for path in assets):
    raise RuntimeError('the fixture cannot add two bounded assets to this profile store')
owned = []
def publish():
    temporary = receipt.with_suffix('.new')
    temporary.write_text(json.dumps(owned))
    temporary.replace(receipt)
publish()
for profile in settings.pop('assets'):
    raw = base64.b64decode(profile['bytes'], validate=True)
    if hashlib.sha256(raw).hexdigest() != profile['fingerprint']:
        raise RuntimeError('the original ICC fixture fingerprint changed')
    path = root/(profile['fingerprint']+'.icc')
    try:
        descriptor = os.open(path, os.O_WRONLY|os.O_CREAT|os.O_EXCL|os.O_NOFOLLOW, 0o600)
    except FileExistsError:
        with path.open('rb') as stream:
            if stream.read(4*1024*1024+1) != raw:
                raise RuntimeError('an existing profile asset differs from its content address')
    else:
        with os.fdopen(descriptor, 'wb') as stream:
            identity = os.fstat(stream.fileno())
            owned.append(dict(path=str(path), device=identity.st_dev, inode=identity.st_ino))
            publish()
            stream.write(raw)
document = json.loads(pathlib.Path(store).read_bytes())
generation = document['generation']
if generation is None:
    generation = {'hidden_bars': []}
if type(generation) is not dict:
    raise RuntimeError('the complete generation preferences are malformed')
generation['display_color'] = settings
document['generation'] = generation
raw = json.dumps(document).encode()
if len(raw) > 1024*1024:
    raise RuntimeError('the seeded complete store exceeds its existing bound')
temporary = pathlib.Path(store+'.color-new')
with temporary.open('xb') as stream:
    os.fchmod(stream.fileno(), 0o600)
    stream.write(raw)
temporary.replace(store)
'''

_CLEAN_COLOR = r'''
import json, pathlib, stat, sys
receipt = pathlib.Path(sys.argv[1])
if receipt.exists():
    for row in json.loads(receipt.read_text()):
        path = pathlib.Path(row['path'])
        try:
            status = path.lstat()
        except FileNotFoundError:
            continue
        if not stat.S_ISREG(status.st_mode) or (status.st_dev, status.st_ino) != (row['device'], row['inode']):
            raise RuntimeError('an owned color asset was replaced before cleanup')
        path.unlink()
    receipt.unlink()
'''

INCONCLUSIVE_SOURCE_STATUSES = frozenset({"truncated", "unavailable"})


def output_record(record: dict) -> OutputRecord:
    rectangle = record.get("guest_rectangle") or {}
    mode = record.get("mode") or {}
    return OutputRecord(
        raw=json.dumps(record, sort_keys=True),
        name=record.get("name", ""),
        snapshot=json.dumps(record.get("snapshot"), sort_keys=True),
        guest_width=int(rectangle.get("width", 0)),
        guest_height=int(rectangle.get("height", 0)),
        refresh_mhz=mode.get("refresh_mhz"),
        scale_percent=record.get("scale_percent"),
        mirror_of=record.get("mirror_of"),
    )


def stored_display(record: dict) -> StoredDisplay:
    mode = record.get("mode") or {}
    return StoredDisplay(
        name=record.get("name", ""),
        orientation=record.get("orientation"),
        mirror_of=record.get("mirror_of"),
        mode_raw=json.dumps(record.get("mode"), sort_keys=True),
        refresh_mhz=mode.get("refresh_mhz"),
        scale_percent=record.get("scale_percent"),
    )


def window_identities_of(observation: dict) -> WindowIdentities:
    """Refuses if either completeness flag is missing (never treats as empty). Tracks every window
    and its owning launch (including original process identity) because windowless startup commands
    may finish normally.
    """
    if not (observation.get("windows_complete") and observation.get("launches_complete")):
        raise StaleObservation("display continuity could not observe every window and launch")
    windows = {(window["id"], window.get("application_id"), window.get("launch_serial"))
               for window in observation["windows"]}
    owners = {window[2] for window in windows}
    launches = {(launch["serial"], launch.get("application_id"),
                 json.dumps(launch.get("process"), sort_keys=True))
                for launch in observation["launches"] if launch["serial"] in owners}
    if {launch[0] for launch in launches} != owners:
        raise StaleObservation("a display window has no observed owning launch")
    return WindowIdentities(observation["session_id"], frozenset(windows), frozenset(launches))


class GuestDisplayConfigurationFixtures(GuestFixtureBackend):
    def __init__(self, guest, bridge, observations, adapter):
        self._init_backend(guest, bridge, observations, with_observer=True)
        self._adapter = adapter
        self._allocation = uuid.uuid4().hex
        self._session_started = False
        self._backup = None
        self._entry_installed = False
        self._references = []
        self._confirmation = None
        self._confirmation_store = None
        self._color_monitors = None
        self._color_receipt = f"/tmp/display-color-{self._allocation}.json"
        self._color_expected_store = None
        self._color_pending_store = None


    def _live(self):
        self._token.check()
        if self._retired:
            raise StaleObservation("the display-configuration fixture has retired")

    @staticmethod
    def _await(deadline, boundary, sample):
        return await_value(
            deadline, boundary, sample, interval=0.2, cap_interval=True, clock=deadline.clock
        )


    def _read_layout(self, deadline) -> PublicLayout:
        deadline.check("reading the public output layout")
        socket = latest_wayland_socket(self._guest)
        probe = self._guest.ssh(
            f"XDG_RUNTIME_DIR={shlex.quote(str(socket.parent))} "
            f"WAYLAND_DISPLAY={shlex.quote(socket.name)} "
            "/opt/seeddesk/seeddesk-wayland-probe --output-layout")
        outputs = json.loads(probe.stdout)["outputs"]
        return PublicLayout(tuple(output_record(record) for record in outputs))

    def read_observation(self, deadline) -> dict:
        self._live()
        return self._observer.read(deadline)

    def _read_identities(self, deadline) -> WindowIdentities:
        return window_identities_of(self.read_observation(deadline))

    def _read_stored(self, deadline) -> StoredState:
        deadline.check("reading the durable display store")
        result = self._guest.ssh("sudo python3 -c " + shlex.quote(_READ_STORE)
                                 + " " + shlex.quote(DESKTOP_STATE_PATH))
        value = json.loads(result.stdout)
        if (type(value) is not dict or set(value) != {"exists", "document"}
                or type(value["exists"]) is not bool
                or (value["exists"] and type(value["document"]) is not dict)
                or (not value["exists"] and value["document"] is not None)):
            raise RuntimeError("the desktop store read did not provide complete evidence")
        if not value["exists"]:
            return StoredState(None, ())
        displays = value["document"].get("displays", [])
        return StoredState(json.dumps(displays, sort_keys=True),
                           tuple(stored_display(record) for record in displays))

    def physical_configuration(self, deadline, *, after_scene=None):
        def sample():
            observation = self.read_observation(deadline)
            outputs = observation["outputs"]
            if len(outputs) != 2:
                raise StaleObservation("the display witness lost a pinned connector")
            rows = []
            for output in outputs:
                rendering = output.get("rendering")
                frame = _completed(rendering.get("completed")) if rendering else None
                if frame is None or frame.kind != "scanout":
                    return None
                if after_scene is not None and frame.scene_revision < after_scene:
                    return None
                rows.append({"name": output["name"], "device": frame.device,
                             "connector": frame.connector, "crtc": frame.crtc,
                             "incarnation": rendering["incarnation"],
                             "submission": frame.submission,
                             "scene_revision": frame.scene_revision,
                             "geometry": output["geometry"], "scale_percent": output["scale_percent"]})
            kernel = self._guest.ssh("sudo python3 -c " + shlex.quote(_READ_CRTCS)
                                     + " " + shlex.quote(json.dumps(rows)))
            modes = json.loads(kernel.stdout)
            after = self.read_observation(deadline)
            if after["session_id"] != observation["session_id"]:
                raise StaleObservation("the broker changed during the kernel mode read")
            current = {output["name"]: output for output in after["outputs"]}
            for row in rows:
                output = current.get(row["name"])
                if (output is None or output.get("rendering", {}).get("incarnation") != row["incarnation"]
                        or output["geometry"] != row["geometry"] or output["scale_percent"] != row["scale_percent"]):
                    raise StaleObservation("the output configuration changed during its kernel mode read")
            return {"session": observation["session_id"], "outputs": rows, "modes": modes}
        return self._await(deadline, "each connector's completed frame and active kernel mode", sample)

    @staticmethod
    def same_physical_configuration(before, after):
        def configuration(value):
            return [(row["name"], row["device"], row["connector"], row["crtc"],
                     row["geometry"], row["scale_percent"]) for row in value["outputs"]]
        return (before["session"] == after["session"] and before["modes"] == after["modes"]
                and configuration(before) == configuration(after))

    def await_physical_rollback(self, before, deadline):
        after = self.physical_configuration(deadline)
        if not self.same_physical_configuration(before, after):
            raise StaleObservation("rollback did not restore both exact active kernel modes and geometry")
        for old, restored in zip(before["outputs"], after["outputs"]):
            if restored["incarnation"] == old["incarnation"]:
                raise StaleObservation("rollback reused a frame from before the modeset")
        atomic_file.write_text(self._guest.work / "display-rollback-physical.json", json.dumps({"before": before, "after": after}))
        return after

    @staticmethod
    def verify_stored_physical(stored, physical):
        records = json.loads(stored.raw) if stored.raw is not None else []
        expected = {record["name"]: record for record in records}
        modes = {mode["name"]: mode for mode in physical["modes"]}
        if set(expected) != set(modes) or len(records) != len(modes):
            raise StaleObservation("the kept store does not cover exactly the active connectors")
        for output in physical["outputs"]:
            record, mode = expected[output["name"]], modes[output["name"]]
            if (record["mode"] != {key: mode[key] for key in ("width", "height", "refresh_mhz")}
                    or record["scale_percent"] != output["scale_percent"]):
                raise StaleObservation("the stored mode or scale differs from the active physical output")

    def verify_physical_mirror(self, deadline):
        adopted = self.read_observation(deadline)
        physical = self.physical_configuration(deadline, after_scene=adopted["scene_revision"])
        stored = self._read_stored(deadline)
        self.verify_stored_physical(stored, physical)
        sources = [row for row in stored.displays if row.mirror_of is None]
        targets = [row for row in stored.displays if row.mirror_of is not None]
        if (len(sources) != 1 or len(targets) != 1 or targets[0].mirror_of != sources[0].name
                or targets[0].refresh_mhz == sources[0].refresh_mhz
                or targets[0].scale_percent == sources[0].scale_percent):
            raise StaleObservation("the physical mirror lacks its independent kept refresh and scale")
        modes = physical["modes"]
        if (modes[0]["width"], modes[0]["height"]) == (modes[1]["width"], modes[1]["height"]):
            raise StaleObservation("the physical mirror did not use its different kept mode")
        return physical

    def outputs(self, *, deadline) -> PublicLayout:
        with operation_scope(deadline, guest=self._guest):
            self._live()
            return self._read_layout(deadline)

    def stored(self, *, deadline) -> StoredState:
        with operation_scope(deadline, guest=self._guest):
            self._live()
            return self._read_stored(deadline)

    def await_layout(self, expected, *, deadline) -> PublicLayout:
        with operation_scope(deadline, guest=self._guest):
            self._live()
            if type(expected) is not PublicLayout:
                raise TypeError("a restored layout must be a public layout snapshot")

            def sample():
                current = self._read_layout(deadline)
                return current if current == expected else None

            return self._await(deadline, "the prior public output configuration", sample)

    def identities_unchanged(self, expected, *, deadline) -> None:
        with operation_scope(deadline, guest=self._guest):
            self._live()
            if type(expected) is not WindowIdentities:
                raise TypeError("continuity compares against retained window identities")
            actual = self._read_identities(deadline)
            if actual != expected:
                raise StaleObservation(
                    "a display transaction replaced an application or canonical window")


    def snapshot(self, name, output=0):
        frame = self._guest.work / f"display-{name}-{output}.ppm"
        self._guest.hmp(f"screendump {frame} display{output}")
        return ppm_image(frame)

    def portrait_scanout(self, *, deadline) -> None:
        with operation_scope(deadline, guest=self._guest):
            self._live()

            def sample():
                width, height, pixels = self.snapshot("portrait")

                def matches(x, y):
                    offset = (y * width + x) * 3
                    return all(abs(pixels[offset + channel] - MENU_BAR_COLOR[channel]) <= 2
                               for channel in range(3))

                # Portrait-right rotates the bottom bar onto the native left edge.
                # Accepting either edge would not prove the rotation's direction.
                if sum(matches(3, y) for y in range(30, height - 30)) > (height - 60) * 0.7:
                    return True
                return None

            self._await(deadline, "the rotated portrait scanout bar", sample)

    def verify_mirrored_scanout(self, name, *, deadline) -> None:
        self._live()
        self.verify_physical_mirror(deadline)

        def sample():
            sw, sh, source = self.snapshot(name, 0)
            tw, th, target = self.snapshot(name, 1)
            factor = min(tw / sw, th / sh)
            left, top = (tw - sw * factor) / 2, (th - sh * factor) / 2
            different = total = 0
            for y in range(8, sh - 8, 11):
                for x in range(8, sw - 8, 11):
                    source_offset = (y * sw + x) * 3
                    target_offset = (min(th - 1, int(top + (y + 0.5) * factor)) * tw
                                     + min(tw - 1, int(left + (x + 0.5) * factor))) * 3
                    total += 1
                    different += max(abs(source[source_offset + c] - target[target_offset + c])
                                     for c in range(3)) > 30
            if different / max(total, 1) >= 0.025:
                return None
            if name == "popup":
                # The fixture paints a 220x140 amber popup. Require its distinctive
                # interior on both actual scanouts; background agreement alone
                # cannot prove the client popup mirrors.
                color = (211, 174, 42)
                counts = [sum(all(abs(pixels[i + c] - color[c]) <= 2 for c in range(3))
                              for i in range(0, len(pixels), 3)) for pixels in (source, target)]
                if counts[0] < 20_000 or counts[1] < 20_000 * factor * factor:
                    return None
            if name == "cursor":
                # At (70,70) plain desktop sits behind the shell's black pointer and pale outline;
                # require both in a tight fitted crop since whole-frame agreement misses a cursor
                # absent on one connector.
                present = []
                for width, pixels, ratio, ox, oy in ((sw, source, 1, 0, 0),
                                                     (tw, target, factor, left, top)):
                    dark = light = 0
                    for y in range(int(oy + 64 * ratio), int(oy + 106 * ratio)):
                        for x in range(int(ox + 64 * ratio), int(ox + 106 * ratio)):
                            pixel = pixels[(y * width + x) * 3:(y * width + x) * 3 + 3]
                            dark += max(pixel) < 12
                            light += min(pixel) > 220
                    present.append(dark >= 8 * ratio * ratio and light >= 8 * ratio * ratio)
                if not all(present):
                    return None
            # A proportionate fit must clear space outside the shared image.
            for x, y in ((tw // 2, 0), (0, th // 2)):
                if x < left - 1 or y < top - 1:
                    offset = (y * tw + x) * 3
                    if max(target[offset:offset + 3]) > 2:
                        raise StaleObservation("projector letterboxing retained unrelated pixels")
            return True

        self._await(deadline, "the composed projector scanout", sample)

    def mirrored_scanout(self, frame, *, deadline) -> None:
        with operation_scope(deadline, guest=self._guest):
            self._live()
            if type(frame) is not MirrorFrame:
                raise TypeError("a mirror scanout names one declared frame pair")
            self.verify_mirrored_scanout(frame.value, deadline=deadline)


    def _launch_session(self, deadline, *, fault=None) -> None:
        if self._session_started:
            self._guest.ssh(f"sudo {TRUSTED_CONTROLLER_PATH} stop")
            self._session_started = False
            await_parallel_login_active(self._guest, deadline)
        suffix = "-fault" if fault else ""
        # Retain cleanup responsibility before the command can create a broker,
        # including a lost launch reply.
        self._session_started = True
        self._guest.ssh(launch_command(
            f"/opt/seeddesk/seeddeskctl{suffix}", f"/opt/seeddesk/seeddesk{suffix}",
            f"/opt/seeddesk/seeddesk-desktop{suffix}", self._guest.application_ids, fault))
        self._session_started = True
        self._references.clear()
        self._confirmation = None
        self._bridge.session_restarted()
        self._observer = ApplicationObserver(self._guest)

    def _install_popup_entry(self, deadline) -> None:
        entry = (
            "[Desktop Entry]\n"
            "Type=Application\n"
            "Name=Popup Probe\n"
            "Exec=/opt/seeddesk/seeddesk-wayland-probe --popup-probe "
            f"--state-directory {POPUP_PROBE_STATE_DIRECTORY}\n"
            "Terminal=false\n"
            "Categories=Utility;\n"
        )
        self._guest.ssh(
            f"rm -rf {POPUP_PROBE_STATE_DIRECTORY}; "
            f"printf %s {shlex.quote(entry)} | sudo tee {POPUP_PROBE_ENTRY_PATH} >/dev/null")
        self._entry_installed = True

    def prepare(self, *, deadline) -> PreparedDisplay:
        with operation_scope(deadline, guest=self._guest) as bound:
            self._live()
            if self._session_started:
                raise StaleObservation("the display-configuration fixture is already prepared")
            backup = self._guest.ssh("sudo python3 -c " + shlex.quote(_BACKUP_STORE)
                                     + " " + shlex.quote(DESKTOP_STATE_PATH))
            self._backup = json.loads(backup.stdout)
            if (type(self._backup) is not dict or set(self._backup) != {"exists", "bytes"}
                    or type(self._backup["exists"]) is not bool
                    or (self._backup["exists"] and type(self._backup["bytes"]) is not str)
                    or (not self._backup["exists"] and self._backup["bytes"] is not None)):
                self._backup = None
                raise StaleObservation("the original display store was not completely backed up")
            if self._backup["exists"]:
                base64.b64decode(self._backup["bytes"], validate=True)
            self._launch_session(bound)
            layout = self._read_layout(bound)
            if len(layout.outputs) != 2:
                raise StaleObservation("the display case needs both pinned connectors")
            # A live terminal and the dependency-free popup client give display
            # continuity real windows and the touch/popup fixtures their client.
            self._references.append(self._bridge.new_terminal(bound))
            self._install_popup_entry(bound)
            self._references.append(self._bridge.menu_entry(
                "Popup Probe", "desktop-entry", True, deadline=bound))
            identities = self._read_identities(bound)
            if not identities.windows:
                raise StaleObservation("no application mapped for display continuity")
            stored = self._read_stored(bound)
        return PreparedDisplay(layout, identities, stored)

    def restart_session(self, *, fault=None, deadline) -> None:
        with operation_scope(deadline, guest=self._guest) as bound:
            self._live()
            if not self._session_started:
                raise StaleObservation("no display session is running to restart")
            if fault is not None and type(fault) is not DisplayFault:
                raise TypeError("a faulted restart names one declared driver fault")
            self._launch_session(bound, fault=None if fault is None else fault.value)


    def _store_document(self, deadline):
        deadline.check("reading complete accepted SDR preferences")
        return json.loads(self._guest.ssh("sudo python3 -c " + shlex.quote(_READ_STORE)
            + " " + shlex.quote(DESKTOP_STATE_PATH)).stdout)["document"]

    def accepted_color_store(self, proposed, deadline):
        """Allow serialization to materialize defaults, preserving prior fields."""
        actual = self._store_document(deadline)
        if (actual["schema"] != proposed["schema"] or actual["displays"] != proposed["displays"]
                or any(actual["generation"].get(key) != value for key, value in proposed["generation"].items())):
            return None
        return actual

    def _monitors(self, deadline):
        physical = self.physical_configuration(deadline)
        pci = self._guest.qmp("human-monitor-command", {"command-line": "info pci"})
        addresses = display_pci_addresses(pci.get("return"))
        result = self._guest.ssh("python3 -c " + shlex.quote(_READ_MONITORS)
            + " " + shlex.quote(json.dumps(physical["outputs"]))
            + " " + shlex.quote(json.dumps(addresses)))
        return json.loads(result.stdout)

    def prepare_color(self, *, deadline):
        with operation_scope(deadline, guest=self._guest):
            self._live()
            # Finish the faulted geometry session before adding any assets.
            self.restart_session(deadline=deadline)
            self._color_monitors = self._monitors(deadline)
            document = self._store_document(deadline)
            sources = [row for row in document["displays"] if row.get("mirror_of") is None]
            mirrors = [row for row in document["displays"] if row.get("mirror_of") is not None]
            if len(sources) != 1 or len(mirrors) != 1 or mirrors[0]["mirror_of"] != sources[0]["name"]:
                raise StaleObservation("the SDR checks need the existing accepted physical mirror")
            self._color_source, self._color_mirror = sources[0]["name"], mirrors[0]["name"]
            self._color_profiles = dict(zip((self._color_source, self._color_mirror), monitor_profiles()))
            # Read the registered broker's actual session HOME/XDG environment,
            # rather than borrowing this SSH process's or the host's paths.
            environment = self._guest.ssh(
                "sudo /usr/bin/python3 /opt/seeddesk/account-session show -p Environment --value").stdout
            values = dict(part.split("=", 1) for part in shlex.split(environment))
            home = values.get("HOME", "")
            data = values.get("XDG_DATA_HOME", "")
            if not home.startswith("/"):
                raise StaleObservation("the live display session has no absolute home")
            root = (data if data.startswith("/") else home + "/.local/share") + "/seeddesk/display-profiles"
            # The normal fresh guest uses Original. Pin its fixed pointer
            # palette by checking its complete appearance preferences; never
            # silently judge a different theme with these byte references.
            appearance = self._guest.ssh("python3 -c " + shlex.quote(
                "import json,pathlib,sys; p=pathlib.Path(sys.argv[1])/'preferences.json'; "
                "print(p.read_text() if p.exists() else 'null')")
                + " " + shlex.quote(home + "/.config/seeddesk/appearance")).stdout
            appearance = json.loads(appearance)
            if appearance is not None and appearance.get("preferences", {}).get("theme", "original") != "original":
                raise StaleObservation("the SDR cursor fixture requires the pinned Original theme")
            preferences = {"mode": "manual", "kelvin": 4000, "start_minute": 1200,
                "end_minute": 420, "profiles": [
                    {"connector": name, "monitor_fingerprint": self._color_monitors[name]["fingerprint"],
                     "profile": profile.fingerprint} for name, profile in self._color_profiles.items()]}
            settings = dict(preferences, assets=[{"fingerprint": profile.fingerprint,
                "bytes": base64.b64encode(profile.icc).decode("ascii")} for profile in monitor_profiles()])
            self._stop_session()
            await_parallel_login_active(self._guest, deadline)
            self._guest.ssh("python3 -c " + shlex.quote(_SEED_COLOR) + " "
                + " ".join(shlex.quote(value) for value in (DESKTOP_STATE_PATH, root,
                    self._color_receipt, json.dumps(settings))))
            self._launch_session(deadline)
            if self._monitors(deadline) != self._color_monitors:
                raise StaleObservation("the known monitors changed during stopped-session color setup")
            self._references.append(self._bridge.menu_entry(
                "Popup Probe", "desktop-entry", True, deadline=deadline))
            self._color_expected_store = self._store_document(deadline)
            if self._color_expected_store["generation"]["display_color"] != preferences:
                raise StaleObservation("the complete seeded color preferences were not retained")
            print("display_sdr_monitors " + json.dumps(self._color_monitors, sort_keys=True), flush=True)

    def color_frames(self, deadline, *, baseline=None, pointer=None):
        # A complete synchronous UI producer round trip precedes the frozen
        # adopted state target. Color-only changes need state, not just scene.
        self._await(deadline, "the complete SDR shell producer", lambda:
            True if _shell(semantic_ui_inventory(self._guest)) is not None else None)
        before = self.read_observation(deadline)
        frames = {}
        for name in self._color_monitors:
            observer = OutputFrameObserver(self._guest, name)
            frames[name] = observer.await_current_state(session=before["session_id"], deadline=deadline)
        if baseline is not None:
            def current():
                value = self.read_observation(deadline)
                require_color_custody(before, value)
                actual = {output["name"]: _completed(output["rendering"]["completed"])
                          for output in value["outputs"]}
                return actual if all(current_color_frame(actual[name],
                    state_revision=frames[name].state_revision, baseline=baseline[name], pointer=pointer)
                    for name in baseline) else None
            frames = self._await(deadline, "a new composed cursor frame on both physical outputs", current)
        after = self.read_observation(deadline)
        require_color_custody(before, after)
        for name, frame in frames.items():
            monitor = self._color_monitors[name]
            if (frame.device, frame.connector) != (monitor["device"], monitor["connector"]):
                raise StaleObservation("a completed SDR frame belongs to another physical monitor")
        return after, frames

    def color_scanouts(self, parameters, deadline, *, baseline, pointer):
        if self._store_document(deadline) != self._color_expected_store:
            raise StaleObservation("the SDR accepted state changed before scanout")
        expected = self._color_expected_store["generation"]["display_color"]
        bindings = {row["connector"]: row["profile"] for row in expected["profiles"]}
        wanted = {self._color_source: self._color_profiles[self._color_source].fingerprint}
        if parameters.mirror_profile:
            wanted[self._color_mirror] = self._color_profiles[self._color_mirror].fingerprint
        if bindings != wanted or expected["mode"] != ("manual" if parameters.night_light else "off"):
            raise StaleObservation("the expected SDR state was not the exact accepted configuration")
        before, frames = self.color_frames(deadline, baseline=baseline, pointer=pointer)
        window = window_color_identity(before)[3]
        source = next(row for row in before["outputs"] if row["name"] == self._color_source)
        point = (window["x"] + window["width"] // 2 - source["geometry"]["x"],
                 window["y"] + window["height"] * 2 // 3 - source["geometry"]["y"])
        evidence = {}
        for name, monitor in self._color_monitors.items():
            image = self.snapshot("sdr-current", int(monitor["head"][-1]))
            width, height, pixels = image
            # Physical source is kept at 100%; mirror fits that source into
            # its own independently configured native mode and scale.
            geometry = source["geometry"]
            factor = min(width / geometry["width"], height / geometry["height"])
            left, top = (width - geometry["width"] * factor) / 2, (height - geometry["height"] * factor) / 2
            x, y = int(left + point[0] * factor), int(top + point[1] * factor)
            profile = self._color_profiles[name] if name in bindings else None
            color = expected_pixel((44, 96, 154), profile=profile, night_light=parameters.night_light)
            if not (8 <= x < width - 8 and 8 <= y < height - 8):
                raise StaleObservation("the static SDR patch lies outside its physical scanout")
            # RGBA8 readback and the 4096-entry transfer LUT each quantize at
            # most one byte here; two codes is the fixed combined ceiling.
            for dy in range(-2, 3):
                for dx in range(-2, 3):
                    pixel = pixels[((y+dy)*width+x+dx)*3:((y+dy)*width+x+dx)*3+3]
                    if any(abs(actual-wanted) > 2 for actual, wanted in zip(pixel, color)):
                        self._color_last_pixels = f"SDR client pixel on {name}: actual={tuple(pixel)}, expected={color}"
                        return None
            # The pointer is pinned over plain desktop at (70,70), outside the
            # client. Nonidentity color disables the cursor plane here: these
            # witnesses cover the composed cursor, not hardware-cursor support.
            dark = expected_pixel((0, 0, 0), profile=profile, night_light=parameters.night_light)
            from .visual_constants import _colour
            light = expected_pixel(_colour("shell", "pointer_outline"),
                profile=profile, night_light=parameters.night_light)
            counts = [0, 0]
            if name in baseline:
                for cy in range(int(top+64*factor), int(top+106*factor)):
                    for cx in range(int(left+64*factor), int(left+106*factor)):
                        pixel = pixels[(cy*width+cx)*3:(cy*width+cx)*3+3]
                        for index, reference in enumerate((dark, light)):
                            counts[index] += all(abs(a-b) <= 2 for a, b in zip(pixel, reference))
                if min(counts) < 3 * factor * factor:
                    self._color_last_pixels = f"composed SDR cursor on {name}: {counts}, expected={dark}/{light}"
                    return None
            evidence[name] = {"submission": frames[name].submission,
                "state_revision": frames[name].state_revision, "pointer": frames[name].pointer,
                "rgb": color, "cursor_pixels": counts}
        after = self.read_observation(deadline)
        require_color_custody(before, after)
        if self._store_document(deadline) != self._color_expected_store or self._monitors(deadline) != self._color_monitors:
            raise StaleObservation("accepted SDR targets/preferences changed across the physical dump")
        print("display_sdr_scanout " + json.dumps(evidence, sort_keys=True), flush=True)
        return before, point

    def color_capture(self, png, observation, point, deadline):
        from portal_client import decode_png_rgb
        width, height, pixels = decode_png_rgb(png)
        source = next(row for row in observation["outputs"] if row["name"] == self._color_source)
        if (width, height) != (source["geometry"]["width"], source["geometry"]["height"]):
            raise StaleObservation("the canonical SDR capture has the wrong source dimensions")
        chunks, position = {}, 8
        while position + 12 <= len(png):
            length = struct.unpack_from(">I", png, position)[0]
            kind = png[position+4:position+8]
            if kind in chunks:
                raise StaleObservation("the canonical SDR capture repeats color metadata")
            if kind in {b"sRGB", b"gAMA", b"cHRM", b"iCCP", b"cICP"}:
                chunks[kind] = png[position+8:position+8+length]
            position += length + 12
        if (chunks != {b"sRGB": b"\0", b"gAMA": struct.pack(">I", 45455),
                b"cHRM": struct.pack(">8I", 31270,32900,64000,33000,30000,60000,15000,6000)}):
            raise StaleObservation("the capture lost its canonical sRGB metadata or acquired an output profile")
        x, y = point
        for dy in range(-2, 3):
            for dx in range(-2, 3):
                pixel = pixels[((y+dy)*width+x+dx)*3:((y+dy)*width+x+dx)*3+3]
                if tuple(pixel) != (44, 96, 154):
                    raise StaleObservation("the canonical capture contains physical monitor tint/profile/calibration")
        require_color_custody(observation, self.read_observation(deadline))
        if self._store_document(deadline) != self._color_expected_store:
            raise StaleObservation("the accepted SDR state changed during canonical capture")
        # One current frame pair is retained on failure; successful checks need
        # no additional frame writes retained in the run's artifacts.
        for monitor in self._color_monitors.values():
            (self._guest.work / f"display-sdr-current-{monitor['head'][-1]}.ppm").unlink(missing_ok=True)
        print("display_sdr_capture canonical_srgb_rgb44_96_154 " + str(width) + "x" + str(height), flush=True)


    def probe_report_command(self, observation) -> str:
        """Read the popup probe's own private /tmp view of its input events."""
        launches = [launch for launch in observation["launches"]
                    if launch.get("application_id") == "desktop-entry"]
        if len(launches) != 1:
            raise StaleObservation("the display fixture has no unique probe process")
        process = launches[0]["process"]
        pid, birth = int(process["pid"]), int(process["start_ticks"])
        script = ("import pathlib,sys; p=pathlib.Path('/proc')/sys.argv[1]; "
                  "birth=lambda: int((p/'stat').read_text().rsplit(')',1)[1].split()[19]); "
                  "assert birth()==int(sys.argv[2]), 'touch consumer birth changed'; "
                  "report=(p/'root'/sys.argv[3].lstrip('/')).read_text(); "
                  "assert birth()==int(sys.argv[2]), 'touch consumer birth changed during read'; "
                  "print(report)")
        return ("sudo python3 -c " + shlex.quote(script) + f" {pid} {birth} "
                + shlex.quote(POPUP_PROBE_STATE_DIRECTORY + "/input-events.json"))


    def capture_failure(self, error, *, deadline) -> None:
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            try:
                observation = self.read_observation(deadline)
                atomic_file.write_text(self._guest.work / "display-failure-observation.json",
                    json.dumps(observation))
                try:
                    probe = self._guest.ssh(self.probe_report_command(observation), check=False)
                    atomic_file.write_text(self._guest.work / "display-failure-touch-report.txt",
                        probe.stdout + probe.stderr)
                except Exception:
                    pass
                atomic_file.write_text(self._guest.work / "display-failure-ui.json",
                    json.dumps(semantic_ui_inventory(self._guest)))
                self.snapshot("failure", 0)
                self.snapshot("failure", 1)
            except Exception as diagnostic:
                error.add_note("display failure evidence unavailable: " + type(diagnostic).__name__)

    def retire_dependents(self, *, deadline) -> None:
        # The broker owns hardware transactions and the runner retires the
        # native launches; this reader owns no process of its own.
        deadline.check("retiring display-configuration observations")

    def restore_resources(self, *, deadline) -> None:
        self._check_not_retired("the display-configuration fixture was already retired")
        self._token.check()
        failures = []
        with operation_scope(deadline, guest=self._guest):
            for label, work in (
                ("session stop", self._stop_session),
                ("fixture cleanup", self._clean_fixture),
                ("color assets cleanup", self._clean_color),
                ("store restoration", self._restore_store),
            ):
                try:
                    work()
                except Exception as error:
                    error.add_note(label + " did not complete")
                    failures.append(error)
        raise_cleanup_failures(failures, note_prefix="additional display cleanup failure: ")
        self._retired = True
        self._references.clear()

    def _stop_session(self) -> None:
        self._guest.ssh(f"sudo {TRUSTED_CONTROLLER_PATH} stop")
        self._session_started = False

    def _clean_color(self) -> None:
        if self._session_started:
            raise RuntimeError("the broker has not stopped; color assets cannot be removed")
        self._guest.ssh("python3 -c " + shlex.quote(_CLEAN_COLOR) + " " + shlex.quote(self._color_receipt))

    def _clean_fixture(self) -> None:
        self._guest.ssh(
            f"sudo rm -f {POPUP_PROBE_ENTRY_PATH} && rm -rf {POPUP_PROBE_STATE_DIRECTORY} && "
            "rm -f /tmp/display-recovery-desktop")
        self._entry_installed = False

    def _restore_store(self) -> None:
        if self._session_started:
            raise RuntimeError("the display broker has not stopped; its store cannot be restored")
        if self._backup is None:
            # Preparation never captured the original bytes, so its true state
            # is unknown; leave the durable store untouched rather than guess.
            return
        if self._backup["exists"]:
            self._guest.ssh(
                f"printf %s {shlex.quote(self._backup['bytes'])} | base64 --decode | sudo tee "
                f"{DESKTOP_STATE_PATH} >/dev/null")
        else:
            self._guest.ssh(f"rm -f {DESKTOP_STATE_PATH}")
