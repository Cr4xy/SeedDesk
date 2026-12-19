#!/usr/bin/python3
"""An isolated timedated contract fixture. Never opens the system bus."""
import json
import os
import sys
import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

DBusGMainLoop(set_as_default=True)
address, mode, record = sys.argv[1:]
if not address.startswith('unix:path=') or '/run/dbus/' in address:
    raise SystemExit('fixture requires an explicit private bus')
bus = dbus.bus.BusConnection(address)
name = dbus.service.BusName('org.freedesktop.timedate1', bus)

class Denied(dbus.DBusException):
    _dbus_error_name = 'org.freedesktop.DBus.Error.AccessDenied'

class Cancelled(dbus.DBusException):
    _dbus_error_name = 'org.freedesktop.PolicyKit1.Error.Failed'

class Invalid(dbus.DBusException):
    _dbus_error_name = 'org.freedesktop.DBus.Error.InvalidArgs'

class Clock(dbus.service.Object):
    def __init__(self):
        super().__init__(bus, '/org/freedesktop/timedate1')
        self.zone = 'Europe/Berlin'
        self.ntp = False
        self.now = 1788770000000000

    def log(self, method, args):
        with open(record, 'a', encoding='utf-8') as output:
            output.write(json.dumps([method, args])+'\n')
        if mode == 'deny':
            raise Denied('fixture authorization refused')
        if mode == 'cancel':
            raise Cancelled('fixture dialog cancelled')
        if mode == 'invalid':
            raise Invalid('fixture timestamp refused')
        if mode == 'disconnect':
            os._exit(0)

    @dbus.service.method('org.freedesktop.DBus.Properties', in_signature='s', out_signature='a{sv}')
    def GetAll(self, interface):
        assert interface == 'org.freedesktop.timedate1'
        return {'Timezone': self.zone, 'CanNTP': mode != 'no-ntp', 'NTP': self.ntp,
                'NTPSynchronized': False, 'TimeUSec': dbus.UInt64(self.now)}

    @dbus.service.method('org.freedesktop.timedate1', out_signature='as')
    def ListTimezones(self):
        return ['UTC', 'Europe/Berlin', 'America/New_York']

    @dbus.service.method('org.freedesktop.timedate1', in_signature='sb')
    def SetTimezone(self, zone, interactive):
        self.log('SetTimezone', [str(zone), bool(interactive)])
        self.zone = str(zone)

    @dbus.service.method('org.freedesktop.timedate1', in_signature='bb')
    def SetNTP(self, enabled, interactive):
        self.log('SetNTP', [bool(enabled), bool(interactive)])
        self.ntp = bool(enabled)

    @dbus.service.method('org.freedesktop.timedate1', in_signature='xbb')
    def SetTime(self, microseconds, relative, interactive):
        self.log('SetTime', [int(microseconds), bool(relative), bool(interactive)])
        assert not relative
        self.now = int(microseconds)

clock = Clock()
print('ready', flush=True)
GLib.MainLoop().run()
