#!/usr/bin/env python3
"""Minimal org.freedesktop.Notifications for headless Linux checks: every notification is one
JSON line on standard output. Needs the system Python with python3-gi."""
import json

from gi.repository import Gio, GLib

XML = """<node><interface name="org.freedesktop.Notifications">
<method name="Notify">
<arg type="s" direction="in"/><arg type="u" direction="in"/><arg type="s" direction="in"/>
<arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="as" direction="in"/>
<arg type="a{sv}" direction="in"/><arg type="i" direction="in"/><arg type="u" direction="out"/>
</method>
<method name="GetCapabilities"><arg type="as" direction="out"/></method>
<method name="GetServerInformation">
<arg type="s" direction="out"/><arg type="s" direction="out"/><arg type="s" direction="out"/><arg type="s" direction="out"/>
</method>
</interface></node>"""
NAME = "org.freedesktop.Notifications"
count = 0


def method_call(_connection, _sender, _path, _interface, method, parameters, invocation):
    global count
    if method == "Notify":
        count += 1
        app, _replaces, _icon, title, text, *_ = parameters.unpack()
        print(json.dumps({"app": app, "title": title, "text": text}), flush=True)
        invocation.return_value(GLib.Variant("(u)", (count,)))
    elif method == "GetCapabilities":
        invocation.return_value(GLib.Variant("(as)", (["body"],)))
    else:
        invocation.return_value(GLib.Variant("(ssss)", ("sink", "test", "1", "1.2")))


def bus_acquired(connection, _name):
    interface = Gio.DBusNodeInfo.new_for_xml(XML).interfaces[0]
    connection.register_object("/org/freedesktop/Notifications", interface, method_call, None, None)


loop = GLib.MainLoop()
Gio.bus_own_name(Gio.BusType.SESSION, NAME, Gio.BusNameOwnerFlags.NONE, bus_acquired,
                 lambda *_: print("READY", flush=True), lambda *_: loop.quit())
loop.run()
