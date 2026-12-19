"""
Compare pixels only in static regions away from caret, clock, and pointer after canonical scene
completion.
Original session and apps stay alive; teardown restores the production generation and fixture files
even on failure.
"""
import base64
import json
import shlex
import uuid
from .gpu_scene_fixtures import GpuSceneExperiment
from .frame_observation import OutputFrameObserver
from .interactive import semantic_ui_inventory
from .journal import journal_event_count, journal_events, journal_snapshot, wait_for_journal
from .keyboard import press_key
from .pointer import prepare_pointer_at, guest_pointer_space
from . import account_locations as locations
from .launch import generation_application_arguments
from .operation import operation_scope
from .reload_refusal import guest_io_stall_microseconds, repeat_starved_refusals
from .visual import ppm_image, settle_frame

WORKER = "/opt/seeddesk/seeddesk-desktop-fault"
RENDERER = "/opt/seeddesk/seeddesk-renderer-fault"
CONTROL = "/opt/seeddesk/seeddeskctl-fault"
CONFIG = "/home/seedtest/.config/seeddesk/gpu-scene-fixture.json"
UNITS = 1024


def _rect(region):
    x, y, width, height = region
    return dict(x=x*UNITS, y=y*UNITS, width=width*UNITS, height=height*UNITS)


def _scene(**values):
    return dict(dict(background=[], scene=[], capture=[], windows=[], effect=None), **values)


def _box(region, fill, corners, border=2, shadow=True):
    return dict(kind="box", element=dict(shape=dict(rectangle=_rect(region), corners=corners),
        fill=fill, border_width=border*UNITS, border_rgba=[20,200,120,255],
        shadow=dict(rgba=[0,80,180,160], blur_radius=8*UNITS, offset=[3*UNITS,4*UNITS]) if shadow else None))


def _compare(actual, expected, tolerance, label, *, inset=0, width=None):
    if len(actual) != len(expected) or not actual or len(actual) % 4:
        raise RuntimeError(label + " has an incomplete image")
    checked = 0
    for index, (a, b) in enumerate(zip(actual, expected)):
        if inset and width is not None:
            pixel = index // 4
            height = len(actual) // 4 // width
            if not (inset <= pixel % width < width-inset and inset <= pixel // width < height-inset):
                continue
        checked += 1
        if abs(a-b) > tolerance:
            raise RuntimeError(f"{label}: pixel {index//4} channel {index%4}: GPU {a}, reference {b}; tolerance {tolerance}")
    if checked == 0:
        raise RuntimeError(label + " contains no measured pixels")


class GuestGpuSceneFixtures:
    def __init__(self, guest, bridge):
        self._guest, self._bridge = guest, bridge
        self._nonce = uuid.uuid4().hex
        self._directory = "/home/seedtest/gpu-scene-" + self._nonce
        self._terminal = None
        self._fixture = dict(scene=_scene())
        self._prepared = False
        self._original = None

    def _write(self, path, data):
        # Keep each argv below Linux's single-argument bound; publish atomically.
        if isinstance(data, str):
            data = data.encode()
        temporary = path + ".gpu-fixture-new"
        self._guest.ssh("rm -f -- " + shlex.quote(temporary))
        for start in range(0, len(data), 32768):
            encoded = base64.b64encode(data[start:start+32768]).decode()
            self._guest.ssh("printf %s " + shlex.quote(encoded) + " | base64 -d >> " + shlex.quote(temporary))
        if not data:
            self._guest.ssh("touch -- " + shlex.quote(temporary))
        self._guest.ssh("mv -- " + shlex.quote(temporary) + " " + shlex.quote(path))

    def prepare(self, *, deadline):
        with operation_scope(deadline, guest=self._guest):
            self._bridge.ensure_unlocked(deadline=deadline)
            self._guest.ssh("mkdir -- " + shlex.quote(self._directory))
            self._guest.ssh("mkdir -p -- " + shlex.quote(CONFIG.rsplit("/",1)[0]))
            self._original = self._guest.ssh("if test -f " + shlex.quote(CONFIG)
                + "; then base64 -w0 -- " + shlex.quote(CONFIG) + "; fi").stdout.strip()
            self._prepared = True
            # The shared lifecycle starts on the production desktop. Only the
            # hot-reloadable worker changes; the broker and its clients survive.
            arguments = generation_application_arguments(WORKER, self._guest.application_ids)
            self._guest.ssh(CONTROL + " stage --desktop " + WORKER + " --renderer " + RENDERER + " " + arguments)

    def _completion(self, deadline):
        semantic_ui_inventory(self._guest)
        observed = self._guest.observe_desktop()
        output = next(value for value in observed["outputs"] if value["index"] == 0)
        if output["scale_percent"] != 100:
            raise RuntimeError("GPU scanout fixture needs its declared unscaled output")
        self._observer = OutputFrameObserver(self._guest, output["name"])
        frame = self._observer.await_current_scene(session=observed["session_id"], deadline=deadline)
        self._pointer = frame.pointer
        self._dimensions = (output["geometry"]["width"], output["geometry"]["height"])

    def _sample(self, region, label, deadline):
        self._completion(deadline)
        frame = settle_frame(self._guest, "gpu-scene-" + label, lambda _: True,
                             deadline_seconds=deadline.remaining)
        width, height, pixels = ppm_image(frame)
        if (width,height) != self._dimensions:
            raise RuntimeError("GPU scanout sample changed its output identity")
        x,y,w,h = region
        if not (0 <= x < x+w <= width and 0 <= y < y+h <= height):
            raise RuntimeError("GPU fixture region lies outside its output")
        rgba = bytearray()
        for row in range(y,y+h):
            for col in range(x,x+w):
                index = (row*width+col)*3
                rgba.extend(pixels[index:index+3]); rgba.append(255)
        return bytes(rgba)

    def _adopt(self, scene, deadline, *, zoom=None, reference_window=None):
        self._fixture = dict(scene=scene, zoom_percent=zoom,
                             reference_window=reference_window)
        self._write(CONFIG, json.dumps(self._fixture))
        # One real input offers the new fixture to the generation. The UI
        # round trip and exact scene completion then order the pixel sample.
        press_key(self._guest, "shift")
        self._completion(deadline)

    def _reference(self, region, source, label, deadline):
        x,y,w,h = region
        input_path = self._directory + "/" + label + "-input.rgba"
        output_path = self._directory + "/" + label + "-reference.rgba"
        self._write(input_path, source)
        config = self._directory + "/" + label + "-reference.json"
        self._write(config, json.dumps(self._fixture))
        self._guest.ssh(" ".join(shlex.quote(str(value)) for value in (
            WORKER,"--seeddesk-gpu-reference",config,input_path,output_path,x,y,w,h,100)))
        result = self._guest.ssh("base64 -w0 -- " + shlex.quote(output_path)).stdout.strip()
        expected = base64.b64decode(result, validate=True)
        deadline.check("reading GPU reference")
        return expected

    def check(self, kind, *, deadline):
        with operation_scope(deadline, guest=self._guest):
            if kind is GpuSceneExperiment.ATLAS:
                self._atlas(deadline)
            elif kind is GpuSceneExperiment.WINDOW:
                self._window(deadline)
            elif kind is GpuSceneExperiment.MAGNIFICATION:
                self._magnification(deadline)
            else:
                raise TypeError("unknown GPU fixture experiment")

    def _reload(self, deadline):
        # Super+W only arms reload; reads before commit hit the old worker and in-flight reads die
        # at swap,
        # so wait for broker journal confirmation (activated or refused) before reading.
        def press_reload():
            before = journal_snapshot(self._guest)
            activated = journal_event_count(before, "desktop_generation_activated")
            refused = journal_event_count(before, "desktop_reload_failed")
            press_key(self._guest, "meta_l-w")
            log, completed = wait_for_journal(self._guest, before, lambda log:
                journal_event_count(log, "desktop_generation_activated") > activated
                or journal_event_count(log, "desktop_reload_failed") > refused, deadline.remaining)
            if not completed:
                raise RuntimeError("Super+W did not commit the staged GPU fixture generation")
            if journal_event_count(log, "desktop_generation_activated") > activated:
                return None
            failures = journal_events(log, "desktop_reload_failed")[refused:]
            if not failures:
                return "the broker recorded a refused reload this harness could not read"
            return failures[0].get("error", "the broker named no cause")

        repeat_starved_refusals(
            press_reload, lambda: guest_io_stall_microseconds(self._guest),
            lambda: deadline.check("GPU fixture generation reload"),
            "the staged GPU fixture generation")

    def _atlas(self, deadline):
        self._reload(deadline)
        self._completion(deadline)
        self._terminal = self._bridge.new_terminal(deadline)
        # No blink in the measured text region. Its static glyph edges provide
        # an independently drawn patterned client beneath the backdrop shader.
        command = "python3 -c 'print(\"\\033[?25l\" + (\"M#MW#MW#MW#MW#MW#MW#M\" + \"\\n\")*12)'"
        marker = self._directory + "/pattern-completed"
        self._bridge.submit_terminal(self._terminal, command + " && touch -- " + shlex.quote(marker), marker, deadline=deadline)
        observed = self._guest.observe_desktop()
        window = next(w for w in observed["windows"] if w["id"] == self._terminal.instance.window)
        r = window["geometry"]
        self._window_id = window["id"]
        self._source_region = (r["x"]+24,r["y"]+52,128,96)
        self._source = self._sample(self._source_region,"pattern",deadline)
        if len(set(self._source[::4])) < 2:
            raise RuntimeError("GPU backdrop fixture mapped no patterned client")
        x,y,_,_ = self._source_region
        region = (x-12,y-12,152,120)
        baseline = self._sample(region,"atlas-base",deadline)
        corners = [dict(kind="radius",size=8*UNITS),dict(kind="cut",size=8*UNITS),dict(kind="square"),dict(kind="radius",size=4*UNITS)]
        fills = [dict(kind="solid",rgba=[120,80,220,200]),
            dict(kind="linear",start=[0,0],end=[1024,1024],colors=[[180,20,70,255],[30,100,210,200]]),
            dict(kind="radial",center=[512,512],radius=600,colors=[[220,180,20,255],[20,60,140,200]])]
        for index, fill in enumerate(fills):
            primitive = _box((x+8,y+8,64,48),fill,corners)
            scene = _scene(); scene["scene"]=[primitive]; scene["capture"]=[primitive]
            self._adopt(scene,deadline)
            reference = self._reference(region,baseline,"box"+str(index),deadline)
            _compare(self._sample(region,"box"+str(index),deadline),reference,3,"shaped box atlas")
        self._adopt(_scene(),deadline)
        baseline = self._sample(region,"blur-base",deadline)
        primitive = dict(kind="backdrop",element=dict(shape=dict(rectangle=_rect((x+8,y+8,80,64)),corners=corners),blur_radius=8*UNITS,tint=[80,20,150,80]))
        scene = _scene();scene["scene"]=[primitive];scene["capture"]=[primitive]
        self._adopt(scene,deadline)
        reference = self._reference(region,baseline,"blur",deadline)
        _compare(self._sample(region,"blur",deadline),reference,4,"client backdrop blur")
        self._adopt(_scene(),deadline)

    def _window(self, deadline):
        x,y,w,h = self._source_region
        visual = dict(window=self._window_id,opacity=0,scale=[500,500],pivot=[x*UNITS,y*UNITS],translation=[40*UNITS,40*UNITS])
        scene = _scene();scene["windows"]=[visual]
        self._adopt(scene,deadline)
        target = (x+40,y+40,w//2,h//2)
        background = self._sample(target,"window-under",deadline)
        image = self._directory + "/window-source.rgba"; self._write(image,self._source)
        visual = dict(visual,opacity=600)
        reference_window = dict(image=image,size=[w,h],rectangle=_rect(self._source_region),transform=visual)
        scene = _scene();scene["windows"]=[visual]
        self._adopt(scene,deadline,reference_window=reference_window)
        expected = self._reference(target,background,"window",deadline)
        _compare(self._sample(target,"window",deadline),expected,4,"window presentation",inset=3,width=target[2])
        self._adopt(_scene(),deadline)

    def _magnification(self, deadline):
        # Reuse the already CPU-checked primitive scene under magnification.
        # The reference magnifies its complete pre-zoom composition, so client
        # surfaces, the SDF pass and sampled backdrop all share the same grid.
        x,y,w,h = self._source_region
        width,height = self._dimensions
        prepare_pointer_at(self._guest, (x+80,y+60), guest_pointer_space(self._guest)[1])
        scene = _scene()
        visual = dict(window=self._window_id,opacity=800,scale=[600,600],
                      pivot=[x*UNITS,y*UNITS],translation=[0,0])
        scene["windows"] = [visual]
        box = _box((x+32,y+32,64,48),dict(kind="solid",rgba=[120,80,220,255]),
                   [dict(kind="radius",size=8*UNITS)]*4)
        blur = dict(kind="backdrop",element=dict(shape=dict(rectangle=_rect((x+96,y+32,48,48)),
                    corners=[dict(kind="cut",size=8*UNITS)]*4),blur_radius=8*UNITS,tint=[20,80,100,60]))
        scene["scene"] = [box,blur]; scene["capture"] = [box,blur]
        self._adopt(scene,deadline)
        image = self._sample((0,0,width,height),"magnifier-source",deadline)
        # Find a genuinely flat patch inside the transformed client, outside
        # the box and blur. A text edge would compare direct texture sampling
        # with a twice-filtered screenshot and test a different operation.
        window_patch = None
        for cy in range(y+4,y+54):
            for cx in range(x+4,x+28):
                colors = {image[(row*width+col)*4:(row*width+col+1)*4]
                    for row in range(cy-3,cy+4) for col in range(cx-3,cx+4)}
                if len(colors) == 1:
                    window_patch = (cx,cy)
                    break
            if window_patch is not None:
                break
        if window_patch is None:
            raise RuntimeError("magnifier fixture has no flat transformed client patch")
        image_path = self._directory + "/magnifier-source.rgba"; self._write(image_path,image)
        # SeedDesk rounds the view origin to a device pixel before fitting it.
        view_x,view_y = (int(value*0.5+0.5) for value in self._pointer)
        target = (2*(x-view_x),2*(y-view_y),320,240)
        reference_window = dict(image=image_path,size=[width,height],rectangle=_rect((0,0,width,height)),
            transform=dict(window=self._window_id,opacity=1000,scale=[2000,2000],pivot=[0,0],
                           translation=[-view_x*2*UNITS,-view_y*2*UNITS]))
        self._adopt(scene,deadline,zoom=200,reference_window=reference_window)
        self._fixture["reference_only"] = True
        expected = self._reference(target,bytes(target[2]*target[3]*4),"magnifier",deadline)
        actual = self._sample(target,"magnifier",deadline)
        # Magnifier redraws client textures and analytic SDF at final scale (magnifying a
        # pre-rasterized reference
        # double-filters edges); compare only flat interiors with cursor outside patches (edges
        # checked at native scale).
        for label,cx,cy in (("box",x+64,y+56),("backdrop",x+128,y+48),("window",*window_patch)):
            px,py = 2*(cx-view_x)-target[0], 2*(cy-view_y)-target[1]
            measured = bytearray(); reference = bytearray()
            for row in range(py-3,py+3):
                start = (row*target[2]+px-3)*4
                measured.extend(actual[start:start+24]); reference.extend(expected[start:start+24])
            _compare(measured,reference,4,"magnified "+label+" interior")
        self._adopt(_scene(),deadline,zoom=100)

    def capture_failure(self, failure, *, deadline):
        with operation_scope(deadline,guest=self._guest):
            settle_frame(self._guest,"gpu-scene-failure",lambda _: True,deadline_seconds=deadline.remaining)

    def retire_dependents(self, *, deadline):
        # The bridge owns the terminal and all command/process receipts. Its
        # independent retirement stage ends that exact native process family.
        pass

    def restore_resources(self, *, deadline):
        if not self._prepared:
            return
        with operation_scope(deadline,guest=self._guest):
            if self._original:
                self._write(CONFIG,base64.b64decode(self._original,validate=True))
            else:
                self._guest.ssh("rm -f -- " + shlex.quote(CONFIG))
            self._guest.ssh("rm -rf -- " + shlex.quote(self._directory))
            arguments=generation_application_arguments("/opt/seeddesk/seeddesk-desktop",self._guest.application_ids)
            self._guest.ssh("/opt/seeddesk/seeddeskctl stage --desktop /opt/seeddesk/seeddesk-desktop --renderer /opt/seeddesk/seeddesk-renderer " + arguments)
            candidate = self._guest.ssh(locations.expand("cat @CANONICAL_GENERATION_PATH@")).stdout.strip()
            result = json.loads(self._guest.ssh("/opt/seeddesk/seeddeskctl activate-bundle --candidate-id " + shlex.quote(candidate)).stdout)
            if result.get("status") != "activated":
                raise RuntimeError("GPU fixture production restoration was refused")
            self._completion(deadline)
