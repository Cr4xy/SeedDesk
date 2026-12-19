"""The GDBus connection a guest program registers itself, with no limit of the library's.

GDBus registers a connection made with `MESSAGE_BUS_CONNECTION`, and the process's shared connection
(`Gio.bus_get_sync`), by a Hello under its 25-second default, which a guest starved on a busy host can outlast.
`registered_connection` opens a connection with `AUTHENTICATION_CLIENT` alone and says Hello itself, naming the
limit the program's other calls name: `GLib.MAXINT`, GDBus's documented no-timeout, where something else bounds the
program, or what is left of its own allowance. A program sent to a guest as text carries the function itself
(`registered_connection_program`), as such a program carries `private_directory`.

GDBus treats a connection it did not register as a peer's, and three things a registered connection does, this one
does not:

* `get_unique_name()` answers None: the name is Hello's answer, which `registered_connection` returns.
* A signal subscription sends the bus no AddMatch, so no broadcast signal arrives (a signal sent to this connection
  alone still does).
* `signal_subscribe` naming a sender, a well-known name or `org.freedesktop.DBus`, returns 0 with only a warning
  on stderr and no exception: the handler is never called.

Calls to bus names, `register_object`, calls that come in by a well-known name, RequestName and emitting signals
work as on a registered connection. A program that needs a signal adds its own match by AddMatch and follows the
sender's owner, as `PublicPortal.receive` does; `scripts/guest_bound_check.py` refuses every `signal_subscribe` in a
program that opens such a connection, since a wait for the signal would run to its bound and a check for its
absence would pass.
"""


def registered_connection(address, timeout_msec):
    """A connection to the bus at `address`, registered by a Hello that waits at most `timeout_msec`, and the unique
    name the bus gave it: GDBus records none for a connection it did not register."""
    from gi.repository import Gio, GLib
    bus = Gio.DBusConnection.new_for_address_sync(address, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT, None, None)
    name, = bus.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "Hello", None,
                          GLib.VariantType.new("(s)"), Gio.DBusCallFlags.NONE, timeout_msec, None).unpack()
    return bus, name


def registered_connection_program() -> str:
    """Python source text that defines `registered_connection`, for a program sent as text. It imports nothing at
    its top, so it may follow a program's opening lines (a `from __future__` import, a `#!` line)."""
    import inspect
    return inspect.getsource(registered_connection)
