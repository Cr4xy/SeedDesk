"""Guest GTK3 chooser using public callbacks and passive bus evidence; importing on the host loads
no toolkit. Must never call PickColor directly—only the installed GTK editor's real button may
originate those two requests.
"""
from __future__ import annotations

import json
import math
import os
from pathlib import Path
import queue
import sys
import time


PORTAL = "org.freedesktop.portal.Desktop"
PATH = "/org/freedesktop/portal/desktop"
SCREENSHOT = "org.freedesktop.portal.Screenshot"
REQUEST = "org.freedesktop.portal.Request"


def decode_response_variant(body):
    """Keep the actual GLib wire types until every color field is checked."""
    if body.get_type_string() != "(ua{sv})":
        raise ValueError("GTK color Response has the wrong wire signature")
    code = body.get_child_value(0).unpack()
    entries = body.get_child_value(1)
    values = {}
    if entries.n_children() > 1:
        raise ValueError("GTK color Response disclosed extra result fields")
    for index in range(entries.n_children()):
        entry = entries.get_child_value(index)
        key = entry.get_child_value(0).unpack()
        color = entry.get_child_value(1).get_variant()
        if key != "color" or color.get_type_string() != "(ddd)":
            raise ValueError("GTK color result is not one (ddd) color")
        values[key] = color.unpack()
    if code not in (0, 1) or (code == 1 and values):
        raise ValueError("GTK color Response was not success or empty Cancel")
    return code, values


class ColorExchange:
    """Bound two actual GTK requests to their unique service and exact replies."""

    def __init__(self, owner, caller):
        if any(type(v) is not str or not v.startswith(":") for v in (owner, caller)):
            raise ValueError("missing unique portal or GTK connection owner")
        self.owner, self.caller = owner, caller
        self.calls = []
        self.expected_paths = {}
        self.paths = {}
        self.responses = {}
        self.cancel_settled = False
        self.barrier_replied = False

    def call(self, serial, token):
        if (type(serial) is not int or serial <= 0 or serial in self.calls
                or len(self.calls) >= 2 or self.calls and not self.cancel_settled
                or type(token) is not str or not token or len(token) > 128
                or not all(c.isascii() and (c.isalnum() or c == "_") for c in token)):
            raise ValueError("GTK repeated or prematurely started a color request")
        self.calls.append(serial)
        self.expected_paths[serial] = ("/org/freedesktop/portal/desktop/request/"
            + self.caller[1:].replace(".", "_") + "/" + token)

    def reply(self, serial, sender, path):
        if (serial not in self.calls or serial in self.paths or sender != self.owner
                or type(path) is not str or len(path) > 512
                or not path.startswith("/org/freedesktop/portal/desktop/request/")
                or path != self.expected_paths.get(serial)
                or path in self.paths.values()):
            raise ValueError("GTK color reply changed its request or portal identity")
        self.paths[serial] = path

    def response(self, sender, path, code, values):
        if (sender != self.owner or path in self.responses or len(self.responses) >= 2
                or type(code) is not int or type(values) is not dict):
            raise ValueError("GTK color response was foreign, repeated or malformed")
        # A Response may precede its method return. It remains unconsumed until
        # that exact return binds it to one of the two observed GTK calls.
        self.responses[path] = (code, values)

    def result(self, index):
        if len(self.calls) <= index:
            return None
        path = self.paths.get(self.calls[index])
        return self.responses.get(path)

    def barrier_reply(self):
        if self.result(0) != (1, {}) or self.barrier_replied:
            raise ValueError("Cancel barrier did not follow this exact empty refusal")
        self.barrier_replied = True

    def settle_cancel(self, rgba, baseline):
        if not self.barrier_replied or self.cancel_settled or rgba != baseline:
            raise ValueError("Cancel was not settled or changed the chooser color")
        self.cancel_settled = True

    def success(self, rgba):
        result = self.result(1)
        if result is None:
            return False
        code, values = result
        color = values.get("color")
        if (code != 0 or set(values) != {"color"} or not isinstance(color, (list, tuple))
                or len(color) != 3 or any(type(v) not in (float, int) or not math.isfinite(v)
                                        for v in color)
                or tuple(color) != (1.0, 0.0, 0.0)):
            raise ValueError("GTK did not receive the one expected opaque red color")
        return rgba == (1.0, 0.0, 0.0, 1.0)

    def evidence(self):
        return dict(portal_owner=self.owner, calls=list(self.calls),
                    paths={str(k): v for k, v in self.paths.items()},
                    responses={k: list(v) for k, v in self.responses.items()},
                    barrier_replied=self.barrier_replied, cancel_settled=self.cancel_settled)


class CancelBarrier:
    """An IO round trip precedes a lower-priority GTK-context observation.

    GTK 3.24.41 gtkcolorpickerportal.c:137-175,189-205 and
    gtkcoloreditor.c:361-387 retain one picker, reject a second pending pick,
    and consume cancellation without a public notification.
    https://github.com/GNOME/gtk/blob/3.24.41/gtk/gtkcolorpickerportal.c
    https://github.com/GNOME/gtk/blob/3.24.41/gtk/gtkcoloreditor.c

    GLib 2.80.0 gio/gdbusprivate.c:802-808 finishes receive dispatch before
    reading the next message; gio/gdbusconnection.c:2264-2313,3950-3958 queues
    signal callbacks at DEFAULT. gio/gtask.c:952-960,1414-1456,1793-1805 either
    runs GTK's GTask callback inline or queues it at DEFAULT as well. Only
    after a same-connection GetId reply may our LOW source observe the chooser.
    glib/gmain.c:4019-4020,4099-4109 drains ready higher priorities first.
    https://github.com/GNOME/glib/tree/2.80.0/gio

    Queuing LOW directly from a filter would race signal scheduling. This
    object is invoked on GTK's main context and never blocks the IO worker.
    """

    def __init__(self, round_trip, enqueue_low, finish):
        self.round_trip, self.enqueue_low, self.finish = round_trip, enqueue_low, finish
        self.started = self.replied = self.finished = False

    def start(self):
        if self.started:
            raise ValueError("Cancel barrier repeated")
        self.started = True
        self.round_trip(self._reply)

    def _reply(self):
        if not self.started or self.replied:
            raise ValueError("Cancel barrier reply repeated")
        self.replied = True
        self.enqueue_low(self._finish)

    def _finish(self):
        if not self.replied or self.finished:
            raise ValueError("Cancel barrier observed before its IO round trip")
        self.finished = True
        self.finish()
        return False


def publish_gtk_geometry(window, chooser, button, solid, publish, **fields):
    """Publish actual readiness even when an installed picker is still hidden."""
    mapped = all(widget.get_mapped() for widget in (window, button, solid))
    fields.update(window=[window.get_allocated_width(), window.get_allocated_height()],
                  window_mapped=window.get_mapped(),
                  show_editor=chooser.get_property("show-editor"),
                  button_visible=button.get_visible(), button_mapped=button.get_mapped(),
                  solid_mapped=solid.get_mapped(), mapped=mapped, enabled=button.is_sensitive(),
                  button_focused=button.has_focus())
    if mapped:
        for key, widget in (("button", button), ("solid", solid)):
            position = widget.translate_coordinates(window, 0, 0)
            if position is None:
                raise ValueError("GTK widget has no top-level coordinates")
            size = widget.get_allocation()
            fields[key] = [position[0], position[1], size.width, size.height]
        if fields.get("phase") == "starting":
            fields["phase"] = "ready"
    publish(**fields)
    if fields["window_mapped"] and fields["show_editor"] and not fields["button_visible"]:
        raise RuntimeError("installed GTK hid its unavailable color picker")


def run_gtk_observed_loop(prepare, connection, observe, run):
    """Observe input only after synchronous toolkit setup has returned.

    PyGObject's GObject constructor keeps the GIL in pygobject_constructv
    (gi/gimodule.c in 3.48.2), including GTK's synchronous proxy creation.
    A Python GDBusWorker filter installed earlier cannot acquire that GIL to
    deliver those replies. Install it before the input loop, after setup.
    https://github.com/GNOME/pygobject/blob/3.48.2/gi/gimodule.c
    """
    prepare()
    observer = connection.add_filter(observe)
    try:
        run()
    finally:
        connection.remove_filter(observer)


class GtkFullscreenRequest:
    """Consume one allocated setup request; repeated file events do no work."""

    def __init__(self, allocation, fullscreen):
        self.allocation, self.fullscreen = allocation, fullscreen
        self.consumed = False

    def accept(self, value):
        if self.consumed:
            return False
        if value != self.allocation:
            raise ValueError("fullscreen setup belongs to another GTK allocation")
        self.consumed = True
        self.fullscreen()
        return True


def main():
    allocation, state_path, lifetime = sys.argv[1:]
    lifetime = float(lifetime)
    if (os.environ.get("SEEDDESK_PROCESS_ALLOCATION") != allocation
            or not math.isfinite(lifetime) or lifetime <= 0):
        raise ValueError("GTK witness lacks its owned lifetime")
    expires = time.monotonic() + lifetime

    def milliseconds():
        remaining = expires - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("GTK witness lifetime expired")
        return max(1, int(remaining * 1000))
    os.environ["GTK_USE_PORTAL"] = "1"
    os.environ["GDK_BACKEND"] = "wayland"
    os.environ["G_MESSAGES_DEBUG"] = "Gtk"
    import gi
    gi.require_version("Gtk", "3.0")
    from gi.repository import Gtk, Gio, GLib, Gdk

    def birth(pid):
        return int(Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[19])

    identity = dict(allocation=allocation, pid=os.getpid(), start_ticks=birth(os.getpid()),
                    parent_pid=os.getppid(), parent_start_ticks=birth(os.getppid()))
    state = dict(identity, schema=1, sequence=0, phase="starting", failure=None,
                 gtk_version=[Gtk.get_major_version(), Gtk.get_minor_version(), Gtk.get_micro_version()],
                 glib_version=[GLib.MAJOR_VERSION, GLib.MINOR_VERSION, GLib.MICRO_VERSION],
                 pygobject_version=gi.__version__,
                 clicks=0, notifications=0)
    loop = GLib.MainLoop()
    failures = []

    def publish(**fields):
        state.update(fields)
        state["sequence"] += 1
        encoded = json.dumps(state)
        if len(encoded.encode()) > 32768:
            raise ValueError("GTK witness exceeded its bounded record")
        target = Path(state_path)
        staged = target.with_suffix(".new")
        staged.write_text(encoded)  # atomic-write: exempt staged sibling, replace publishes whole record
        staged.replace(target)

    def fail(error):
        if not failures:
            failures.append(error)
            publish(phase="failed", failure=type(error).__name__ + ": " + str(error)[:512])
        loop.quit()
        return False

    try:
        # Both guest recipes already install this converter: Ubuntu declares
        # python3-gi-cairo; Arch declares python-gobject and python-cairo.
        # Importing Gtk alone does not establish DrawingArea's Cairo support.
        gi.require_foreign("cairo")
    except ImportError as error:
        fail(RuntimeError("GTK Cairo foreign converter unavailable: " + str(error)))
        raise
    state["cairo_foreign_converter"] = True
    Gtk.init([])
    connection = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    owner = connection.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus",
        "org.freedesktop.DBus", "GetNameOwner", GLib.Variant("(s)", (PORTAL,)),
        GLib.VariantType.new("(s)"), Gio.DBusCallFlags.NONE,
        milliseconds(), None).unpack()[0]
    exchange = ColorExchange(owner, connection.get_unique_name())
    publish(bus=connection.get_unique_name(), exchange=exchange.evidence())
    properties = connection.call_sync(owner, PATH, "org.freedesktop.DBus.Properties", "GetAll",
        GLib.Variant("(s)", (SCREENSHOT,)), GLib.VariantType.new("(a{sv})"),
        Gio.DBusCallFlags.NONE, milliseconds(), None)
    publish(screenshot_properties=properties.unpack()[0])
    messages, watched = queue.SimpleQueue(), set()
    chooser = None
    baseline = (0.0, 1.0, 0.0, 1.0)
    barrier = None

    def rgba():
        color = chooser.get_rgba()
        return (color.red, color.green, color.blue, color.alpha)

    def update():
        fields = dict(exchange=exchange.evidence())
        if chooser is not None:
            fields["rgba"] = rgba()
            if exchange.success(rgba()) and state["notifications"] > 0:
                fields["phase"] = "succeeded"
        publish(**fields)

    def settled():
        try:
            exchange.barrier_reply()
            exchange.settle_cancel(rgba(), baseline)
            publish(phase="cancel-settled", rgba=rgba(), exchange=exchange.evidence())
        except Exception as error:
            fail(error)

    def round_trip(done):
        def replied(conn, result, _data):
            try:
                bus_id = conn.call_finish(result).unpack()
                if len(bus_id) != 1 or not isinstance(bus_id[0], str) or not bus_id[0]:
                    raise ValueError("GetId supplied no bus identity")
                done()
            except Exception as error:
                fail(error)
        connection.call("org.freedesktop.DBus", "/org/freedesktop/DBus",
            "org.freedesktop.DBus", "GetId", None, GLib.VariantType.new("(s)"),
            Gio.DBusCallFlags.NONE, milliseconds(), None, replied, None)

    def drain():
        nonlocal barrier
        try:
            while not messages.empty():
                incoming, message = messages.get_nowait()
                if isinstance(message, Exception):
                    raise message
                kind, variant = message.get_message_type(), message.get_body()
                if not incoming:
                    if variant.get_type_string() != "(sa{sv})":
                        raise ValueError("GTK PickColor has the wrong wire signature")
                    body = variant.unpack()
                    exchange.call(message.get_serial(), body[1].get("handle_token"))
                elif kind == Gio.DBusMessageType.METHOD_RETURN:
                    if variant.get_type_string() != "(o)":
                        raise ValueError("GTK PickColor reply has no actual object path")
                    body = variant.unpack()
                    exchange.reply(message.get_reply_serial(), message.get_sender(), body[0])
                elif kind == Gio.DBusMessageType.ERROR:
                    raise ValueError("GTK PickColor method returned an error")
                else:
                    code, values = decode_response_variant(variant)
                    exchange.response(message.get_sender(), message.get_path(), code, values)
                    observed = dict(state.get("wire_responses", {}))
                    observed[message.get_path()] = dict(response="(ua{sv})",
                        color="(ddd)" if "color" in values else None)
                    state["wire_responses"] = observed
                update()
            if exchange.result(0) is not None and barrier is None:
                if exchange.result(0) != (1, {}):
                    raise ValueError("first GTK request did not return empty Cancel")
                barrier = CancelBarrier(round_trip,
                    lambda callback: GLib.idle_add(callback, priority=GLib.PRIORITY_LOW), settled)
                barrier.start()
        except Exception as error:
            fail(error)
        return False

    def observe(_connection, message, incoming, *_unused):
        try:
            kind = message.get_message_type()
            if (not incoming and kind == Gio.DBusMessageType.METHOD_CALL
                    and message.get_destination() in {PORTAL, owner}
                    and message.get_interface() == SCREENSHOT and message.get_path() == PATH
                    and message.get_member() == "PickColor"):
                watched.add(message.get_serial())
            elif not (incoming and (
                    kind in {Gio.DBusMessageType.METHOD_RETURN, Gio.DBusMessageType.ERROR}
                    and message.get_reply_serial() in watched
                    or kind == Gio.DBusMessageType.SIGNAL and message.get_interface() == REQUEST
                    and message.get_member() == "Response")):
                return message
            messages.put((incoming, message))
        except Exception as error:
            messages.put((incoming, error))
        GLib.idle_add(drain, priority=GLib.PRIORITY_DEFAULT)
        return message

    window = Gtk.Window(title="GTK color chooser witness")
    window.set_decorated(False)
    # GTK's local map event can precede the broker's mapped-window identity.
    # The fixture publishes this one request after observing that exact peer.
    fullscreen = GtkFullscreenRequest(allocation, window.fullscreen)
    fullscreen_path = Path(state_path + ".fullscreen")
    fullscreen_monitor = Gio.File.new_for_path(str(fullscreen_path)).monitor_file(
        Gio.FileMonitorFlags.NONE, None)
    def request_fullscreen(*_unused):
        try:
            if fullscreen.consumed or not fullscreen_path.exists():
                return
            if fullscreen.accept(fullscreen_path.read_text()):
                button.grab_focus()
                publish(fullscreen_requested=True)
        except Exception as error:
            fail(error)
    fullscreen_monitor.connect("changed", request_fullscreen)
    layout = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
    window.add(layout)
    chooser = Gtk.ColorChooserWidget(show_editor=True)
    chooser.set_use_alpha(False)
    initial = Gdk.RGBA()
    initial.red, initial.green, initial.blue, initial.alpha = baseline
    chooser.set_rgba(initial)
    layout.pack_start(chooser, False, False, 0)
    solid = Gtk.DrawingArea()
    layout.pack_start(solid, True, True, 0)
    solid.connect("draw", lambda _widget, cr: (cr.set_source_rgb(1, 0, 0), cr.paint(), False)[-1])

    def children(widget):
        result = []
        if isinstance(widget, Gtk.Container):
            widget.forall(result.append)
        return result

    def picker_buttons(widget):
        found = []
        if isinstance(widget, Gtk.Button):
            image = widget.get_image() or widget.get_child()
            if isinstance(image, Gtk.Image) and image.get_icon_name()[0] == "color-select-symbolic":
                found.append(widget)
        for child in children(widget):
            found.extend(picker_buttons(child))
        return found

    buttons = picker_buttons(chooser)
    if len(buttons) != 1:
        raise ValueError("installed GTK has no unique real eyedropper button")
    button = buttons[0]

    def clicked(_button):
        try:
            publish(clicks=state["clicks"] + 1, clicked_rgba=rgba())
        except Exception as error:
            fail(error)

    def notified(*_unused):
        try:
            state["notifications"] += 1
            update()
        except Exception as error:
            fail(error)

    button.connect_after("clicked", clicked)
    chooser.connect("notify::rgba", notified)

    def geometry(*_unused):
        try:
            publish_gtk_geometry(window, chooser, button, solid, publish,
                phase=state["phase"], rgba=rgba(), bus=connection.get_unique_name(),
                exchange=exchange.evidence())
        except Exception as error:
            fail(error)
        return False

    for widget in (window, button, solid):
        widget.connect("size-allocate", lambda *_unused: GLib.idle_add(geometry, priority=GLib.PRIORITY_LOW))
        widget.connect("map", lambda *_unused: GLib.idle_add(geometry, priority=GLib.PRIORITY_LOW))
    button.connect("notify::has-focus", lambda *_unused: GLib.idle_add(geometry, priority=GLib.PRIORITY_LOW))
    window.connect("delete-event", lambda *_unused: fail(RuntimeError("GTK witness closed early")))
    timer = GLib.timeout_add(milliseconds(),
                            lambda: fail(TimeoutError("GTK witness lifetime expired")))
    try:
        GLib.idle_add(geometry, priority=GLib.PRIORITY_LOW)
        run_gtk_observed_loop(window.show_all, connection, observe, loop.run)
        if failures:
            raise failures[0]
    finally:
        fullscreen_monitor.cancel()
        GLib.source_remove(timer)
        window.destroy()


if __name__ == "__main__":
    main()
