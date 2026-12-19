"""GTK producer kept alive by its owner inside the terminal shell.

No host import executes this source: the fixture copies it into its allocation.
"""

import json, os, pathlib, sys
import gi
version, name, directory, allocation = sys.argv[1:]
assert os.environ["SEEDDESK_PROCESS_ALLOCATION"] == allocation
expected_parent = int(os.environ["APPEARANCE_SHELL_PID"])
assert os.getppid() == expected_parent
def birth(pid):
    return int(pathlib.Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[19])
start_ticks, parent_start_ticks = birth(os.getpid()), birth(expected_parent)
gi.require_version("Gtk", version)
from gi.repository import Gio, Gtk, GLib
root = pathlib.Path(directory)
if version == "3.0":
    assert Gtk.init_check(None)[0]
else:
    assert Gtk.init_check()
settings = Gtk.Settings.get_default()
assert settings is not None
# Use toolkit-owned decorations without overriding their layout. Reading only
# the font missed GTK's close-only fallback after opting into the portal.
window = Gtk.Window(title="GTK window controls " + name)
window.set_default_size(480, 240)
header = Gtk.HeaderBar()
window.set_titlebar(header)
if version == "3.0":
    header.set_show_close_button(True)
    window.add(Gtk.Label(label="Window controls from the desktop settings"))
else:
    header.set_show_title_buttons(True)
    window.set_child(Gtk.Label(label="Window controls from the desktop settings"))

def children(widget):
    result = []
    if version == "3.0":
        # HeaderBar's title buttons are internal children, omitted by get_children.
        if isinstance(widget, Gtk.Container):
            widget.forall(result.append)
        return result
    child = widget.get_first_child()
    while child is not None:
        result.append(child)
        child = child.get_next_sibling()
    return result

def visible_buttons(widget, in_button=False):
    in_button = in_button or isinstance(widget, Gtk.Button)
    result = []
    if in_button and isinstance(widget, Gtk.Image) and widget.get_mapped() and widget.is_sensitive():
        icon = widget.get_icon_name()
        if version == "3.0":
            icon = icon[0]
        allocation = widget.get_allocation()
        if icon and allocation.width > 0 and allocation.height > 0:
            result.append(icon)
    for child in children(widget):
        result.extend(visible_buttons(child, in_button))
    return result

# The portal's settings are asked with no limit of the call's own: GLib.MAXINT
# is GDBus's documented no-timeout, where -1 would leave each call to its
# 25-second default. The fixture's owner bounds and retires this producer.
bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
def read_one(namespace, key):
    return bus.call_sync("org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop",
                         "org.freedesktop.portal.Settings", "ReadOne", GLib.Variant("(ss)", (namespace, key)),
                         GLib.VariantType.new("(v)"), Gio.DBusCallFlags.NONE, GLib.MAXINT, None).unpack()[0]
changes = []
def public_value(value):
    return json.loads(json.dumps(value))
def setting_changed(_connection, _sender, _path, _interface, _signal, parameters):
    namespace, key, value = parameters.unpack()
    changes.append([str(namespace), str(key), public_value(value)])
bus.signal_subscribe("org.freedesktop.portal.Desktop", "org.freedesktop.portal.Settings", "SettingChanged",
                     "/org/freedesktop/portal/desktop", None, Gio.DBusSignalFlags.NONE, setting_changed)
setting_keys = {
    "org.freedesktop.appearance": ("color-scheme", "accent-color"),
    "org.gnome.desktop.interface": ("font-name", "monospace-font-name", "text-scaling-factor"),
    "org.gnome.desktop.wm.preferences": ("button-layout",),
}
loop = GLib.MainLoop()
def sample():
    show = (root / (name + ".show")).exists()
    if show != window.get_visible():
        if show:
            if version == "3.0":
                window.show_all()
            window.present()
        else:
            window.hide()
    data = dict(allocation=allocation, pid=os.getpid(), start_ticks=start_ticks,
                parent_pid=expected_parent, parent_start_ticks=parent_start_ticks, bus=os.environ["DBUS_SESSION_BUS_ADDRESS"],
                gtk_version=[Gtk.get_major_version(), Gtk.get_minor_version(), Gtk.get_micro_version()],
                backend=os.environ.get("GDK_BACKEND"), portal_opt_in=os.environ.get("GDK_DEBUG"),
                font=settings.get_property("gtk-font-name"), dpi=settings.get_property("gtk-xft-dpi"),
                decoration_layout=settings.get_property("gtk-decoration-layout"),
                window_visible=window.get_visible(), buttons=visible_buttons(header),
                dark=int(read_one("org.freedesktop.appearance", "color-scheme")),
                accent=list(read_one("org.freedesktop.appearance", "accent-color")), changes=changes,
                settings={namespace: {key: public_value(read_one(namespace, key)) for key in keys}
                          for namespace, keys in setting_keys.items()})
    staged = root / (name + ".tmp")
    staged.write_text(json.dumps(data))  # atomic-write: exempt staged sibling; replace() publishes it whole
    staged.replace(root / (name + ".json"))
    if (root / (name + ".stop")).exists():
        loop.quit()
        return False
    return True
GLib.timeout_add(100, sample)
try:
    sample()
    loop.run()
finally:
    window.destroy()
    finished = dict(allocation=allocation, pid=os.getpid(), start_ticks=start_ticks)
    staged = root / (name + ".finished.tmp")
    staged.write_text(json.dumps(finished))  # atomic-write: exempt staged sibling; replace() publishes it whole
    staged.replace(root / (name + ".finished"))
