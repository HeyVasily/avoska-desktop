#!/usr/bin/env python3
"""Minimal org.kde.StatusNotifierWatcher for headless Linux checks.

It plays the part of a desktop panel: tray icons register here. Every change is one line on
standard output, `REGISTER <item>` or `UNREGISTER <item>`. Needs the system Python with
python3-gi.

Adapted from tools/sni_watcher.py of https://github.com/HeyVasily/rust-desktop-comparison,
Copyright (c) 2026 HeyVasily, MIT License (LICENSES/MIT-rust-desktop-comparison.txt).
"""
from gi.repository import Gio, GLib

XML = """<node><interface name="org.kde.StatusNotifierWatcher">
<method name="RegisterStatusNotifierItem"><arg type="s" direction="in" name="service"/></method>
<method name="RegisterStatusNotifierHost"><arg type="s" direction="in" name="service"/></method>
<property name="RegisteredStatusNotifierItems" type="as" access="read"/>
<property name="IsStatusNotifierHostRegistered" type="b" access="read"/>
<property name="ProtocolVersion" type="i" access="read"/>
<signal name="StatusNotifierItemRegistered"><arg type="s"/></signal>
<signal name="StatusNotifierItemUnregistered"><arg type="s"/></signal>
<signal name="StatusNotifierHostRegistered"/>
</interface></node>"""
PATH = "/StatusNotifierWatcher"
NAME = "org.kde.StatusNotifierWatcher"

items = {}
interface = Gio.DBusNodeInfo.new_for_xml(XML).interfaces[0]


def log(line):
    print(line, flush=True)


def register(connection, sender, argument):
    # Some libraries pass an object path instead of a bus name.
    item = sender + argument if argument.startswith("/") else argument
    if item in items:
        return
    owner = item.split("/")[0]

    def vanished(connection, _name):
        Gio.bus_unwatch_name(items.pop(item))
        log(f"UNREGISTER {item}")
        connection.emit_signal(None, PATH, NAME, "StatusNotifierItemUnregistered", GLib.Variant("(s)", (item,)))

    items[item] = Gio.bus_watch_name_on_connection(connection, owner, Gio.BusNameWatcherFlags.NONE, None, vanished)
    log(f"REGISTER {item}")
    connection.emit_signal(None, PATH, NAME, "StatusNotifierItemRegistered", GLib.Variant("(s)", (item,)))


def method_call(connection, sender, _path, _interface, method, parameters, invocation):
    if method == "RegisterStatusNotifierItem":
        register(connection, sender, parameters.unpack()[0])
    invocation.return_value(None)


def get_property(_connection, _sender, _path, _interface, name):
    return {
        "RegisteredStatusNotifierItems": GLib.Variant("as", list(items)),
        "IsStatusNotifierHostRegistered": GLib.Variant("b", True),
        "ProtocolVersion": GLib.Variant("i", 0),
    }[name]


def bus_acquired(connection, _name):
    connection.register_object(PATH, interface, method_call, get_property, None)


loop = GLib.MainLoop()
Gio.bus_own_name(Gio.BusType.SESSION, NAME, Gio.BusNameOwnerFlags.NONE, bus_acquired,
                 lambda *_: log("READY"), lambda *_: loop.quit())
loop.run()
