#!/usr/bin/env python3
"""Reads the running application over AT-SPI, as a screen reader does (Linux).

  atspi_probe.py dump                 all elements as one JSON list
  atspi_probe.py act NAME [ACTION]    runs an action (default: the first) and prints the events
  atspi_probe.py watch SECONDS        prints the events of that time

Needs the system Python with gir1.2-atspi-2.0.
"""
import json
import sys
import time

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib  # noqa: E402

STATES = ("enabled", "sensitive", "checkable", "checked", "expandable", "expanded", "focusable", "focused", "selected",
          "editable", "read_only", "showing")


def application():
    for _ in range(100):
        desktop = Atspi.get_desktop(0)
        for index in range(desktop.get_child_count()):
            child = desktop.get_child_at_index(index)
            if child and "avoska" in (child.get_name() or "").lower() and child.get_child_count():
                return child
        time.sleep(0.1)
    sys.exit("the application is not on the accessibility bus")


def walk(node):
    yield node
    for index in range(node.get_child_count()):
        child = node.get_child_at_index(index)
        if child:
            yield from walk(child)


def role(node):
    name = node.get_role_name()
    # The older at-spi2 of Ubuntu 24.04 (2.52) has another name for the same role.
    return "button" if name == "push button" else name


def describe(node):
    states = node.get_state_set()
    text = node.get_text_iface()
    return {
        "role": role(node),
        "name": node.get_name(),
        "description": node.get_description(),
        "states": [name for name in STATES if states.contains(getattr(Atspi.StateType, name.upper()))],
        "actions": [node.get_action_name(at) for at in range(node.get_n_actions())] if node.get_action_iface() else [],
        "text": Atspi.Text.get_text(text, 0, Atspi.Text.get_character_count(text)) if text else None,
    }


def events_during(task, seconds):
    events = []

    def seen(event):
        source, name, kind = event.source, None, None
        try:
            name, kind = (source.get_name(), role(source)) if source else (None, None)
        except GLib.GError:
            pass  # a row that is out of view by now
        events.append({"type": event.type, "detail": event.detail1, "name": name, "role": kind})

    listener = Atspi.EventListener.new(seen)
    for kind in ("object:state-changed", "object:active-descendant-changed", "object:children-changed", "focus"):
        listener.register(kind)
    loop = GLib.MainLoop()
    GLib.timeout_add(200, lambda: task() and False)
    GLib.timeout_add(int(200 + seconds * 1000), loop.quit)
    loop.run()
    return events


def main():
    command, *arguments = sys.argv[1:]
    root = application()
    if command == "dump":
        print(json.dumps([describe(node) for node in walk(root)]))
    elif command == "watch":
        print(json.dumps(events_during(lambda: print("READY", flush=True), float(arguments[0]))))
    else:
        node = next((node for node in walk(root) if node.get_name() == arguments[0] and node.get_action_iface()), None)
        if node is None:
            sys.exit(f"no element {arguments[0]!r} with actions")
        names = [node.get_action_name(at) for at in range(node.get_n_actions())]
        index = names.index(arguments[1]) if len(arguments) > 1 else 0
        print(json.dumps(events_during(lambda: node.do_action(index), 1.5)))


main()
