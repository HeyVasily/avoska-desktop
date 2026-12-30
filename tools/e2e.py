#!/usr/bin/env python3
"""End-to-end checks and measurements of the built application against a real Syncthing.

  e2e.py --suite checks    behaviour: window, tray, keyboard, clipboard, accessibility, syncing, ...
  e2e.py --suite measure   processor time, memory and the 200 000-file tree

Every check starts its own Syncthing in a temporary directory. On Linux it also starts its own
display, message bus and home; on Windows and macOS it uses the session of the machine and
replaces the clipboard, so run it there on a disposable machine only.
"""
import argparse
import contextlib
import json
import os
import platform
import re
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import traceback
from datetime import datetime
from pathlib import Path
from types import SimpleNamespace

import psutil

from connect_checks import CONNECT_CHECKS
from desktop import (TOOLS, App, Blocked, Desktop, LinuxDesktop, NoDesktop, macos_windows, native_elements, run,
                     windows_tray_buttons)
from mcp_client import Mcp
from rest_checks import REST_CHECKS
from share_checks import SHARE_CHECKS
from state_checks import STATE_CHECKS
from sync_checks import SYNC_CHECKS
from sync_pair import differences
from syncthing_fixture import Syncthing, connect, new_device_id, stop_tree, wait_for

ROOT = TOOLS.parent
LINUX = sys.platform.startswith("linux")
EXE = "avoska-desktop.exe" if sys.platform == "win32" else "avoska-desktop"
LARGE_SCREEN = (3840, 2160)
CPU_LIMIT, MEMORY_LIMIT = 0.1, 50  # percent of one core, MB
LATENCY_P99, LATENCY_MAX = 100, 250  # milliseconds
# Checks that a system provably does not allow, for example {("darwin", "keyboard"): "why"}. Any
# other blocked check makes the run fail. Only the log of a real run is a reason for an entry.
ACCEPTED_BLOCKS = {}
UNICODE = "Папка — Ünï ✓ 日本"
CHECKS = {"checks": [], "measure": []}


def check(suite, only=lambda kind: True):
    def register(function):
        CHECKS[suite].append((function.__name__, function, only))
        return function
    return register


def on_linux(kind):
    return kind in ("x11", "wayland")


def on_x11(kind):
    return kind == "x11"


class Context:
    """One check: its Syncthing instances, its application and its files."""

    def __init__(self, options, desktop, output, name):
        self.options, self.desktop, self.output, self.name = options, desktop, output, name
        self.temporary = tempfile.TemporaryDirectory(prefix="avoska-e2e-", ignore_cleanup_errors=True)
        self.dir = Path(self.temporary.name)
        self.running = []
        self.apps = []
        self.at_end = []
        self.result = {}

    def syncthing(self, name="one", directory=None, version=None):
        syncthing = Syncthing(directory or self.dir / name, version)
        self.running.append(syncthing)
        return syncthing.start()

    def small_folders(self):
        """Two connected devices that share one folder, and a folder of this device only."""
        one, two = self.syncthing("one"), self.syncthing("two")
        connect(one, two)
        files = self.dir / "files"
        for name in ("Documents/plan.txt", "Documents/Reports/2025/q1.txt", "Documents/notes.txt",
                     "Photos/one.jpg", "Photos/two.jpg", "readme.txt"):
            (files / name).parent.mkdir(parents=True, exist_ok=True)
            (files / name).write_text(name * 50, encoding="utf-8")
        one.add_folder("family", "Family archive", files, [two.id()])
        two.add_folder("family", "Family archive", self.dir / "other", [one.id()])
        one.add_folder("local", "Local notes", self.dir / "local")
        for folder in ("family", "local"):
            one.wait_idle(folder)
        two.wait_idle("family", complete=True)
        wait_for("the other device to be complete", lambda: one.get(
            "/rest/db/completion", folder="family", device=two.id())["completion"] == 100)
        return one, two

    def app(self, syncthing, *args, binary=None, **options):
        name = f"{self.name}-app{len(self.apps) or ''}"
        app = App(binary or self.options.app, syncthing.home, self.output, name, self.desktop.env, args, **options)
        self.apps.append(app)
        return app

    def mcp_app(self, syncthing, *args, more_env=None):
        mcp = Mcp()
        app = self.app(syncthing, *args, binary=self.options.mcp_app, more_env={**mcp.env, **(more_env or {})})
        app.wait("ready", port=syncthing.port)
        return app, mcp.connect()

    def ready(self, syncthing, *args, focus=False, **options):
        """A started application that shows the table of the folders."""
        app = self.app(syncthing, *args, **options)
        app.wait("ready", port=syncthing.port)
        wait_for("the window", lambda: self.desktop.window(app))
        if focus:
            self.desktop.activate(app)
        time.sleep(0.5)
        return app

    def close_window(self, app, state="hidden"):
        """Closes the window from outside and waits for what the application makes of it."""
        mark = app.mark()
        self.desktop.close(app)
        try:
            app.wait("window", mark, seconds=10, state=state)
        except AssertionError as error:
            # Tell an application that hangs from one that did not get the request.
            self.screenshot("not-closed")
            mark = app.mark()
            app.second()
            time.sleep(2)
            raise AssertionError("the window was not closed; the application responds: "
                                 f"{len(app.events()) > mark}") from error
        return mark

    def screenshot(self, name):
        return self.desktop.screenshot(f"{self.name}-{name}")

    def close(self):
        for app in self.apps:
            app.stop()
        keys = [syncthing.key for syncthing in self.running]
        for syncthing in self.running:
            syncthing.stop()
        for task in self.at_end:
            task()
        self.temporary.cleanup()
        for app in self.apps:
            text = app.output()
            assert not any(key in text for key in keys), "the API key is in the output of the application"
            # The state log is JSON, which doubles the backslashes of Windows.
            for path in (str(self.dir), json.dumps(str(self.dir))[1:-1]):
                assert path not in text, "a path is in the output of the application"
            assert "panicked" not in text, "the application panicked"
        self.result["output"] = sorted({line for app in self.apps for line in app.noise()})[:20]


def differs(desktop, app, before, after):
    """Whether the window has changed. The rest of the screen, such as a clock, does not count."""
    from PIL import Image, ImageChops
    with Image.open(before) as one, Image.open(after) as two:
        region = desktop.region(app, two)
        return ImageChops.difference(one.convert("RGB").crop(region), two.convert("RGB").crop(region)).getbbox()


def press(desktop, app, key, kind, /, **fields):
    """A key and what the state log has to say about it."""
    mark = app.mark()
    desktop.key(key)
    return app.wait(kind, mark, **fields)


def open_files(desktop, app):
    """The files of the first folder, with the keyboard: the table has it when the window opens."""
    mark = app.mark()
    press(desktop, app, "Return", "dialog", kind="Folder")
    press(desktop, app, "Return", "dialog", kind="Files")
    app.wait("tree", mark, rows=3)
    app.wait("tree-focus", mark, focus=True)


# Checks on every system, through the build with the MCP server


@check("checks")
def selection_and_folders(test):
    """Uncheck and apply, check again, add a folder, pause: the results in Syncthing."""
    one, _two = test.small_folders()
    picked = test.dir / "picked"
    picked.mkdir()
    app, mcp = test.mcp_app(one, more_env={"AVOSKA_E2E_PICK_FOLDER": str(picked)})
    mcp.open_files(app, "Family archive")
    app.wait("tree", rows=3)
    mcp.act("Documents", "Expand")
    app.wait("tree", rows=6)
    mark = app.mark()
    mcp.act("notes.txt")
    app.wait("check", mark, check=0, dirty=True)
    mcp.screenshot(test.output / f"{test.name}-unchecked.png")
    mcp.click("Apply")
    app.wait("applied", mark, ok=True)
    ignore = test.dir / "files/.stignore"
    lines = ignore.read_text(encoding="utf-8").splitlines()
    assert len(lines) == 3 and lines[1] == "/Documents/notes.txt", lines
    one.scan("family")  # with the new patterns
    for directory in ("files", "other"):
        assert (test.dir / directory / "Documents/notes.txt").exists(), "an unchecked file is gone"
    mark = app.mark()
    mcp.act("Documents")
    app.wait("check", mark, check=1)
    mcp.click("Apply")
    app.wait("applied", mark, ok=True)
    assert not ignore.exists()

    mcp.close_dialog(app)
    mcp.click("Add folder")
    app.wait("dialog", mark, kind="AddFolder")
    mcp.set_value("Name of the folder", UNICODE)
    mcp.click("Choose directory…")
    app.wait("picked", mark)
    mcp.click("Path on this computer")
    mcp.key("Return")
    added = wait_for("the new folder", lambda: next(
        (folder for folder in one.get("/rest/config/folders") if folder["label"] == UNICODE), None))
    assert Path(added["path"]) == picked and added["type"] == "sendreceive", added
    app.wait("added", ok=True)
    app.wait("dialog", mark, kind="Folder")
    mcp.close_dialog(app)
    mcp.expect(UNICODE, description="Only here, 0 B · 0 files")

    for label, paused in (("Pause syncing", True), ("Resume syncing", False)):
        mcp.click(label)
        own = one.id()
        wait_for(label, lambda: all(device["paused"] == paused for device in one.get("/rest/config/devices")
                                    if device["deviceID"] != own))
    mcp.screenshot(test.output / f"{test.name}-end.png")


@check("checks")
def new_files_and_a_pause(test):
    """Content that comes later appears, and a selection can be applied to a paused folder."""
    one = test.syncthing()
    files = test.dir / "files"
    one.add_folder("late", "Late files", files)
    one.wait_idle("late")
    app, mcp = test.mcp_app(one)
    mcp.open_files(app, "Late files")
    app.wait("tree", rows=0)
    mark = app.mark()
    (files / "first.txt").write_text("first")
    one.scan("late")
    app.wait("tree", mark, rows=1)
    (files / "second.txt").write_text("second")
    one.scan("late")
    mark = app.mark()
    mcp.act("Refresh the files")
    app.wait("tree", mark, rows=2)

    mcp.act("second.txt")
    one.request("PATCH", "/rest/config/folders/late", {"paused": True})
    app.wait("selected", mark, paused=True)
    mcp.click("Apply")
    app.wait("applied", mark, ok=True)
    mcp.find("This folder is paused. The selection is saved and is used when the folder is resumed.")
    wait_for("Apply to be disabled", lambda: not mcp.properties("Apply").get("accessibleEnabled"), 5)
    time.sleep(0.3)  # the button changes its colour slowly
    mcp.screenshot(test.output / f"{test.name}-saved.png")
    assert not mcp.find_all("Dismiss"), "there is an error message"
    assert "/second.txt" in (files / ".stignore").read_text(encoding="utf-8").splitlines()
    mark = app.mark()
    one.request("PATCH", "/rest/config/folders/late", {"paused": False})
    app.wait("tree", mark, rows=2)
    assert mcp.properties("second.txt").get("accessibleChecked") is not True


@check("checks")
def hide_and_show(test):
    """Closing hides the window, a second launch shows it, while Syncthing keeps running."""
    one, _two = test.small_folders()
    app, mcp = test.mcp_app(one)
    # A second launch also shows a window that is open, and leaves its dialog as it is.
    mcp.open_files(app, "Family archive")
    mark = app.mark()
    app.second()
    app.wait("window", mark, state="shown")
    wait_for("the window", lambda: test.desktop.window(app))
    mcp.act("Documents", "Expand")
    app.wait("tree", mark, rows=6)
    test.screenshot("dialog")
    mcp.close_dialog(app)
    for _ in range(test.options.cycles):
        mark = app.mark()
        app.second("--e2e-send", "close")
        app.wait("window", mark, state="hidden")
        wait_for("the window to disappear", lambda: not test.desktop.window(app))
        app.second()
        app.wait("window", mark, state="shown")
        wait_for("the window", lambda: test.desktop.window(app))
    assert mcp.properties("Family archive")
    test.screenshot("end")
    if sys.platform == "darwin":
        test.result["status_items"] = len(macos_windows(app.process.pid, layer=25))
        assert test.result["status_items"], "no icon in the menu bar"


AT_LOGIN = "Start in the tray when I log in"


def save_settings(app, mcp, *switches, **limits):
    """Presses these switches and fills in these limits, then saves. Returns the mark before."""
    mark = app.mark()
    mcp.open_dialog(app, "Settings", "Settings")
    app.wait("autostart", mark)
    for switch in switches:
        mcp.act(switch)
    for field, value in limits.items():
        wait_for("the limits", lambda: mcp.properties(field).get("accessibleEnabled"))
        mcp.set_value(field, value)
    mark = app.mark()
    mcp.click("Save")
    app.wait("settings", mark, ok=True)
    app.wait("dialog", mark, kind="None")
    return mark


@check("checks")
def about_and_autostart(test):
    """The switch, also when the system or the user of the system has switched it off."""
    one = test.syncthing()
    app, mcp = test.mcp_app(one)
    app.wait("autostart", on=False)
    mcp.open_dialog(app, "Settings", "Settings")
    mcp.find("#MadeWithSlint")
    mcp.screenshot(test.output / f"{test.name}-about.png")
    mark = app.mark()
    mcp.click("Cancel")
    app.wait("dialog", mark, kind="None")
    assert not autostart_entry(test.desktop)
    try:
        app.wait("autostart", save_settings(app, mcp, AT_LOGIN), on=True)
        entry = autostart_entry(test.desktop)
        for part in ("avoska-desktop", "--hidden", "--syncthing-home", str(one.home), "--instance"):
            assert part in entry, f"{part}: {entry}"
        # The program was moved, and the user has added something.
        added = "X-GNOME-Autostart-Delay=9\n" if on_linux(test.desktop.kind) else ""
        old = re.sub(r"""([\\/])(?=avoska-desktop(\.exe)?["<])""", r"\1gone\1", entry)
        assert old != entry
        app.stop()
        write_autostart_entry(test.desktop, old + added)
        before = approval()
        app, mcp = test.mcp_app(one)
        app.wait("autostart", on=True)
        assert (autostart_entry(test.desktop), approval()) == (entry + added, before)
        app.wait("autostart", save_settings(app, mcp, AT_LOGIN), on=False)
        assert not autostart_entry(test.desktop)
        # LaunchAgents have no such switch.
        for switch_off in [] if sys.platform == "darwin" else SWITCHED_OFF:
            save_settings(app, mcp, AT_LOGIN)
            app.stop()
            switch_off(test.desktop)
            before = autostart_entry(test.desktop), approval()
            app, mcp = test.mcp_app(one)
            app.wait("autostart", on=False)
            assert (autostart_entry(test.desktop), approval()) == before, "the choice of the system was changed"
            app.wait("autostart", save_settings(app, mcp, AT_LOGIN), on=True)
            assert (approval() or b"\2")[0] == 2, approval()
            app.wait("autostart", save_settings(app, mcp, AT_LOGIN), on=False)
    finally:
        if sys.platform == "win32":
            forget_autostart()


ENTRY = "avoska-desktop-e2e"
RUN = r"Software\Microsoft\Windows\CurrentVersion\Run"
APPROVED = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run"


def autostart_entry(desktop):
    if sys.platform == "win32":
        return registry_value(RUN)
    path = autostart_file(desktop)
    return path.read_text(encoding="utf-8") if path.exists() else None


def autostart_file(desktop):
    return Path(desktop.home.name) / (f"Library/LaunchAgents/{ENTRY}.plist" if sys.platform == "darwin"
                                      else f".config/autostart/{ENTRY}.desktop")


def write_autostart_entry(desktop, text):
    if sys.platform == "win32":
        import winreg
        with winreg.CreateKey(winreg.HKEY_CURRENT_USER, RUN) as key:
            winreg.SetValueEx(key, ENTRY, 0, winreg.REG_SZ, text)
    else:
        autostart_file(desktop).write_text(text, encoding="utf-8")


def registry_value(path):
    import winreg
    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, path) as key:
            return winreg.QueryValueEx(key, ENTRY)[0]
    except FileNotFoundError:
        return None


def approval():
    """What the Task Manager has about the entry: it begins with 2 when it is on and 3 when it is off."""
    return registry_value(APPROVED) if sys.platform == "win32" else None


def switched_off_by_the_task_manager(time_of_it):
    def switch_off(_desktop):
        import winreg
        with winreg.CreateKey(winreg.HKEY_CURRENT_USER, APPROVED) as key:
            winreg.SetValueEx(key, ENTRY, 0, winreg.REG_BINARY, b"\x03\0\0\0" + time_of_it)
    return switch_off


def forget_autostart():
    import winreg
    for path in (RUN, APPROVED):
        with contextlib.suppress(FileNotFoundError), winreg.OpenKey(winreg.HKEY_CURRENT_USER, path, 0,
                                                                    winreg.KEY_SET_VALUE) as key:
            winreg.DeleteValue(key, ENTRY)


def switched_off_by(line):
    def switch_off(desktop):
        write_autostart_entry(desktop, autostart_entry(desktop) + line + "\n")
    return switch_off


SWITCHED_OFF = ([switched_off_by_the_task_manager(bytes(range(1, 9))), switched_off_by_the_task_manager(bytes(8))]
                if sys.platform == "win32" else
                [switched_off_by("Hidden=true"), switched_off_by("X-GNOME-Autostart-enabled=false"),
                 switched_off_by("OnlyShowIn=Elsewhere;")])


@check("checks", lambda kind: kind == "win32")
def name_in_the_task_manager(test):
    """Windows takes it from the program."""
    text = run(["powershell", "-NoProfile", "-Command", "(Get-Item $env:APP).VersionInfo.FileDescription"],
               env={**os.environ, "APP": str(test.options.app)}, timeout=60)
    assert text.strip() == "Avoska", text


@check("checks")
def limits_and_notifications(test):
    """Only what was edited is sent, and there is no notification when they are off."""
    one, _two = test.small_folders()
    one.request("PATCH", "/rest/config/options", {"maxSendKbps": 77, "limitBandwidthInLan": True})
    app, mcp = test.mcp_app(one)
    before = one.get("/rest/config")
    save_settings(app, mcp, "Show notifications", Receiving="512")
    assert differences(before, one.get("/rest/config")) == ["/options/maxRecvKbps"]
    assert one.get("/rest/config/options")["maxRecvKbps"] == 512
    save_settings(app, mcp, Receiving="0", Sending="0")
    after = one.get("/rest/config/options")
    assert (after["maxRecvKbps"], after["maxSendKbps"], after["limitBandwidthInLan"]) == (0, 0, True), after
    app.stop()
    app, mcp = test.mcp_app(one)
    (test.dir / "files/.stfolder").rename(test.dir / "marker")
    one.scan("family", has_error=True)
    app.wait("tray", kind="Error")
    if not on_linux(test.desktop.kind):
        return
    time.sleep(1)
    assert "{" not in test.desktop.notifications.read_text()
    (test.dir / "marker").rename(test.dir / "files/.stfolder")
    one.scan("family")
    save_settings(app, mcp, "Show notifications")
    (test.dir / "files/.stfolder").rename(test.dir / "marker")
    one.scan("family", has_error=True)
    wait_for("the notification", lambda: "Family archive" in test.desktop.notifications.read_text())


@check("checks")
def connection_errors(test):
    """What the window says without a usable Syncthing."""
    one = test.syncthing()
    # The application reads its own copy, so Syncthing can run while the copy is wrong.
    home = test.dir / "copy"
    home.mkdir()
    config = home / "config.xml"
    good = (one.home / "config.xml").read_text(encoding="utf-8")
    config.write_text(good, encoding="utf-8")
    app, mcp = test.mcp_app(SimpleNamespace(home=home, port=one.port))
    one.stop()
    app.wait("connection", state="NotRunning")
    mcp.find("Syncthing is not running")
    mcp.screenshot(test.output / f"{test.name}-not-running.png")
    mark = app.mark()
    config.write_text(good.replace(one.key, "wrong-key"), encoding="utf-8")
    one.start()
    mcp.click("Retry")
    app.wait("connection", mark, state="AuthFailed")
    config.write_text(good.replace('tls="false"', 'tls="true"'), encoding="utf-8")
    mcp.click("Retry")
    app.wait("connection", mark, state="Unsupported")
    config.unlink()
    mcp.click("Retry")
    app.wait("connection", mark, state="NotFound")
    config.write_text(good, encoding="utf-8")
    mcp.click("Retry")
    app.wait("ready", mark)


def many_folders(test, devices=12, folders=40):
    """More devices and folders than there is room for."""
    one = test.syncthing()
    ids = [new_device_id(test.dir / f"device-{number}") for number in range(1, devices + 1)]
    for number, device in enumerate(ids, 1):
        one.request("POST", "/rest/config/devices",
                    {"deviceID": device, "name": f"Device {number:02}", "addresses": ["tcp://127.0.0.1:1"]})
    for number in range(1, folders + 1):
        shares = [device for at, device in enumerate(ids) if (number + at) % 3]
        one.add_folder(f"f{number}", f"Folder {number:02}", test.dir / f"folders/{number}", shares)
    return one


@check("checks")
def large_table(test):
    """12 devices and 40 folders: the cursor scrolls both ways and the names of the folders stay."""
    app, mcp = test.mcp_app(many_folders(test))
    window = mcp.call("get_window_properties", windowHandle=mcp.window)
    scale = window.get("scaleFactor") or 1
    width, height = (window["size"][side] / scale for side in ("width", "height"))

    def place(label):
        found = mcp.properties(label)
        position = found.get("absolutePosition", {})
        return position.get("x", 0), position.get("y", 0), found["size"]["width"], found["size"]["height"]

    def in_view(label):
        if not mcp.find_all(label):  # what is scrolled away is not always there
            return False
        x, y, wide, high = place(label)
        return 0 <= x and x + wide <= width + 1 and 0 <= y and y + high <= height

    names = place("Folder 01")[0]
    assert not in_view("Folder 01, Device 12"), "there is nothing to scroll"
    mcp.screenshot(test.output / f"{test.name}-start.png")
    mcp.key("End")
    app.wait("cursor", row=1, column=12)
    wait_for("the last device", lambda: in_view("Folder 01, Device 12") and in_view("Device 12"), 5)
    assert place("Folder 01")[0] == names, "the names of the folders have moved"
    for _ in range(39):
        mcp.key("Down")
    app.wait("cursor", row=40, column=12)
    wait_for("the last folder", lambda: in_view("Folder 40, Device 12") and in_view("Folder 40"), 5)
    assert place("Folder 40")[0] == names and in_view("Device 12"), "the names or the header have moved"
    mcp.screenshot(test.output / f"{test.name}-end.png")
    mcp.key("Home")
    app.wait("cursor", row=40, column=0)
    for _ in range(40):
        mcp.key("PageUp")
    app.wait("cursor", row=1, column=0)
    wait_for("the first folder", lambda: in_view("Folder 01"), 5)
    mcp.key("Right")
    wait_for("the first device", lambda: in_view("Folder 01, Device 01") and in_view("Device 01"), 5)


@check("checks", on_x11)
def small_window(test):
    """The smallest size: everything that can be used is inside the window, also in a dialog."""
    one, two = test.small_folders()
    app, mcp = test.mcp_app(one)
    window = wait_for("the window", lambda: test.desktop.window(app))
    run(["xdotool", "windowsize", "--sync", window, "800", "560"], test.desktop.env)
    size = wait_for("the small window", lambda: (found := mcp.call(
        "get_window_properties", windowHandle=mcp.window)["size"])["width"] == 800 and found)
    assert size["height"] == 560, size

    def inside(*labels):
        for label in labels:
            found = mcp.properties(label)
            x, y = (found.get("absolutePosition", {}).get(axis, 0) for axis in "xy")
            assert x >= 0 and y >= 0 and x + found["size"]["width"] <= 800 \
                and y + found["size"]["height"] <= 560, (label, found)

    inside("Settings", "Pause syncing", "Add folder", "Laptop", "Family archive", "Family archive, Laptop",
           "Local notes, Laptop")
    mcp.screenshot(test.output / f"{test.name}-table.png")
    mcp.open_files(app, "Family archive")
    app.wait("tree", rows=3)
    inside("Close", "Refresh the files", "Documents", "Discard", "Apply")
    mcp.screenshot(test.output / f"{test.name}-files.png")
    mcp.close_dialog(app)

    # The dialogs about devices, for which a third one asks for a connection.
    three = test.syncthing("three")
    three.request("POST", "/rest/config/devices", {"deviceID": one.id(), "addresses": [
        f"tcp://127.0.0.1:{one.listen_port}"]})
    mcp.expect("Inbox", description="1 request")
    asked = one.get("/rest/cluster/pending/devices")[three.id()]["name"]
    owner = "Owner, stored only on this computer"
    for label, kind, *labels in (
            ("Connect device", "ConnectNear", "Nearby", "Enter ID", "My ID", "Cancel"),
            ("Enter ID", "ConnectCode", "Device ID", "Cancel", "Continue"),
            ("My ID", "ConnectMine", "QR code with the ID of this computer", "Device ID", "Copy device ID", "Done"),
            ("Close", "None", "Inbox", "Connect device"),
            ("Inbox", "Inbox", asked, "Done"),
            (asked, "Request", "Device ID", "Name on this computer", owner, "Decline permanently", "Decline", "Accept"),
            ("Close", "None"),
            ("Laptop", "Device", "Copy device ID", "Remove device", "Name and owner", "Done"),
            ("Name and owner", "EditDevice", "Name on this computer", owner, "Cancel", "Save"),
            ("Cancel", "Device"),
            ("Remove device", "RemoveDevice", "Cancel", "Remove")):
        mcp.open_dialog(app, label, kind)
        if kind == "Request":
            mcp.act("Decline permanently")
            mcp.expect("Decline permanently", checked=True)
        inside(*labels)
        mcp.screenshot(test.output / f"{test.name}-{kind}.png")

    # The dialogs about folders, also with the list of the modes open.
    two.add_folder("offered", "Offered", test.dir / "offered", [one.id()])
    mcp.expect("Inbox", description="2 requests")
    mode, modes = "Mode on this computer", ("Send and receive", "Send only", "Receive only")
    path, choose = "Path on this computer", "Choose directory…"
    for label, kind, *labels in (
            ("Close", "None"),
            ("Add folder", "AddFolder", path, choose, "Name of the folder", mode, *modes, "Cancel"),
            ("Close", "None"),
            ("Family archive", "Folder", mode, *modes, "Choose files", "Connect device",
             "Remove from this computer", "Done"),
            ("Remove from this computer", "RemoveFolder", "Cancel", "Remove from this computer"),
            ("Cancel", "Folder"), ("Close", "None"),
            ("Family archive, Laptop", "StopShare", "Do not show further offers of this folder",
             "Cancel", "Stop sharing"),
            ("Cancel", "None"),
            ("Inbox", "Inbox", asked, "Offered", "Done"),
            ("Offered", "Offer", "Where to save it", choose, mode, *modes, "Decline permanently", "Decline",
             "Accept folder")):
        mcp.open_dialog(app, label, kind)
        if mode in labels:
            mcp.act(mode)
        if kind == "Offer":
            mcp.act("Decline permanently")
            mcp.expect("Decline permanently", checked=True)
        inside(*labels)
        mcp.screenshot(test.output / f"{test.name}-{kind}.png")


@check("checks")
def light_and_dark(test):
    """Both colour schemes draw the whole window and a dialog in their own colours."""
    from PIL import Image, ImageStat
    one, _two = test.small_folders()
    for scheme in ("light", "dark"):
        app, mcp = test.mcp_app(one, more_env={"AVOSKA_E2E_COLOR_SCHEME": scheme})
        for part in ("table", "dialog"):
            if part == "dialog":
                mcp.open_dialog(app, "Family archive", "Folder")
            time.sleep(0.3)
            path = test.output / f"{test.name}-{scheme}-{part}.png"
            mcp.screenshot(path)
            with Image.open(path) as shot:
                grey = shot.convert("L")
                middle = grey.crop([side * share // 4 for side, share in zip(grey.size * 2, (1, 2, 3, 3))])
                brightness = ImageStat.Stat(middle).mean[0]
            assert (brightness > 128) == (scheme == "light"), f"{scheme} {part}: {brightness}"
        app.stop()


@check("checks", on_linux)
def language(test):
    """The window speaks the language of the system, and English when it does not know that one."""
    one = test.syncthing()
    for locale, label in (("ru_RU.UTF-8", "Настройки"), ("fi_FI.UTF-8", "Settings"), ("C.UTF-8", "Settings")):
        app, mcp = test.mcp_app(one, more_env={
            "AVOSKA_LANGUAGE": None, "LANGUAGE": None, "LC_ALL": None, "LC_MESSAGES": None, "LANG": locale})
        mcp.find(label)
        app.stop()


# Checks of the files on two devices, see sync_checks.py. They look at the disk and reach the window
# through the MCP server, so on Linux one of the two sessions is enough.
CHECKS["checks"] += [(name, function, lambda kind: kind != "wayland")
                     for name, function in SYNC_CHECKS + CONNECT_CHECKS + SHARE_CHECKS + STATE_CHECKS]
# Checks without a window, see rest_checks.py. They belong to the suite `checks`.
REST = [(name, function, lambda kind: True) for name, function in REST_CHECKS]


# Checks of the plain build with real input


@check("checks", on_x11)
def minimized_window_asks_nothing(test):
    """Nobody sees the devices nearby in a minimized window, so Syncthing is not asked for them."""
    one, _two = test.small_folders()
    app, mcp = test.mcp_app(one)
    window = wait_for("the window", lambda: test.desktop.window(app))
    mcp.open_dialog(app, "Connect device", "ConnectNear")
    mark = app.mark()
    app.wait("asks-nearby", mark, seconds=15)
    run(["xdotool", "windowminimize", "--sync", window], test.desktop.env)
    wait_for("a minimized window", test.desktop.is_minimized)
    asked = len(app.events("asks-nearby"))
    time.sleep(12)  # more than two intervals
    assert len(app.events("asks-nearby")) == asked, "a minimized window asks"
    mark = app.mark()
    app.second()
    app.wait("asks-nearby", mark, seconds=15)


@check("checks")
def keyboard(test):
    one, _two = test.small_folders()
    app = test.ready(one, focus=True)
    desktop = test.desktop
    if desktop.kind == "wayland":
        desktop.fill_screen(app)
    open_files(desktop, app)
    steps = [("Down", "row", {"row": 1}), ("Up", "row", {"row": 0}), ("Right", "tree", {"rows": 6}),
             ("Down", "row", {"row": 1}), ("Down", "row", {"row": 2}), ("Down", "row", {"row": 3}),
             ("space", "check", {"check": 0}), ("space", "check", {"check": 1}), ("Left", "row", {"row": 0}),
             ("Left", "tree", {"rows": 3})]
    before = test.screenshot("0")
    for number, (key, kind, fields) in enumerate(steps, 1):
        mark = app.mark()
        desktop.key(key)
        app.wait(kind, mark, **fields)
        time.sleep(0.2)
        after = test.screenshot(str(number))
        # The change has to be on the screen too, not only in the model.
        assert differs(desktop, app, before, after), f"{key} changed nothing on the screen"
        before = after
    mark = app.mark()
    desktop.key("shift+Tab")
    app.wait("tree-focus", mark, focus=False)
    desktop.key("Tab")
    app.wait("tree-focus", mark, focus=True)


@check("checks")
def table_keyboard(test):
    """The cursor goes through devices, folders and cells. Return opens a dialog or changes a cell."""
    from PIL import Image
    one, _two = test.small_folders()
    app = test.ready(one, focus=True)
    desktop = test.desktop
    if desktop.kind == "wayland":
        desktop.fill_screen(app)
    before = test.screenshot("0")
    with Image.open(before) as image:
        left, top, right, bottom = desktop.region(app, image)
        inside = left >= 0 and top >= 0 and right <= image.width and bottom <= image.height
        assert inside, f"the window at {(left, top, right, bottom)} does not fit the screen {image.size}"
    steps = [("Right", "cursor", {"row": 1, "column": 1}), ("Up", "cursor", {"row": 0, "column": 1}),
             ("Return", "dialog", {"kind": "Device"}), ("Escape", "dialog", {"kind": "None"}),
             ("Down", "cursor", {"row": 1, "column": 1}), ("Down", "cursor", {"row": 2, "column": 1}),
             ("Return", "folder", {"action": "share", "ok": True}), ("Home", "cursor", {"row": 2, "column": 0}),
             ("Return", "dialog", {"kind": "Folder"}), ("Escape", "dialog", {"kind": "None"}),
             ("Up", "cursor", {"row": 1, "column": 0}), ("End", "cursor", {"row": 1, "column": 1})]
    for number, (key, kind, fields) in enumerate(steps, 1):
        press(desktop, app, key, kind, **fields)
        time.sleep(0.2)
        after = test.screenshot(str(number))
        assert differs(desktop, app, before, after), f"{key} changed nothing on the screen"
        before = after


@check("checks")
def clipboard(test):
    one, _two = test.small_folders()
    app = test.ready(one, focus=True)
    desktop = test.desktop
    desktop.clipboard_write("before")
    desktop.key("Tab")  # from the table to the name of this computer
    press(desktop, app, "Return", "dialog", kind="OwnDevice")
    desktop.key("shift+Tab")  # from Done to Copy
    desktop.key("space")
    wait_for("the device ID in the clipboard", lambda: desktop.clipboard_read() == one.id(), 5)
    press(desktop, app, "Escape", "dialog", kind="None")

    for _ in range(2):  # the table, the button for a new folder
        desktop.key("shift+Tab")
    press(desktop, app, "Return", "dialog", kind="AddFolder")
    desktop.clipboard_write(UNICODE)
    desktop.key("ctrl+v")
    if LINUX:
        desktop.paste_with_caps_lock()
    test.screenshot("pasted")
    desktop.clipboard_write("between")
    desktop.key("ctrl+a")
    desktop.key("ctrl+c")
    expected = UNICODE * (2 if LINUX else 1)
    wait_for("the pasted text in the clipboard", lambda: desktop.clipboard_read() == expected, 5)


@check("checks", on_linux)
def close_to_tray(test):
    """The window goes to the tray and comes back, by click and by the menu."""
    one, _two = test.small_folders()
    app = test.ready(one)
    cycles(test, app, test.options.cycles)
    noise = [line for line in app.noise() if re.search("error|warn|panic", line, re.I)]
    assert not noise, noise


def cycles(test, app, count):
    desktop = test.desktop
    first = test.screenshot("0")
    memory = []
    for number in range(1, count + 1):
        mark = test.close_window(app)
        wait_for("the window to disappear", lambda: not desktop.window(app))
        memory.append(round(memory_bytes(psutil.Process(app.process.pid)) / 1e6, 2))
        if number % 2:
            desktop.click_tray()
        else:
            desktop.choose_in_tray("Open")
        app.wait("window", mark, state="shown")
        wait_for("the window", lambda: desktop.window(app))
        time.sleep(0.5)
        shot = test.screenshot(str(number))
        assert_same_window(first, shot)
    test.result["hidden_memory_mb"] = memory


def assert_same_window(first, shot):
    """The window can come back at another place, so its content is compared by its colours."""
    from PIL import Image, ImageStat
    with Image.open(first) as one, Image.open(shot) as two:
        means = [ImageStat.Stat(image.convert("RGB")).mean for image in (one, two)]
        spread = max(ImageStat.Stat(two.convert("RGB").crop((200, 100, 1100, 650))).stddev)
    assert spread > 5, "the window is blank"
    assert all(abs(a - b) < 6 for a, b in zip(*means)), f"the window looks different: {means}"


@check("checks", on_linux)
def tray_menu(test):
    one, _two = test.small_folders()
    app = test.ready(one)
    desktop = test.desktop
    assert "Up to date" in desktop.tray_menu() and desktop.tray_property("Title") == "Avoska"
    for name in ("a_b & c.txt", "plan 2.txt", "last.txt"):
        (test.dir / "files" / name).write_text(name, encoding="utf-8")
        one.scan("family")
    changes = [f"{name} · changed here" for name in ("last.txt", "plan 2.txt", "a_b & c.txt")]
    wait_for("the last changes in the menu", lambda: changes == [
        label for label in desktop.tray_menu() if " · " in label])
    assert not any(desktop.tray_menu()[label][1] for label in changes), "they lead nowhere"
    desktop.choose_in_tray("Pause syncing")
    app.wait("tray", kind="Paused")
    own = one.id()
    others = [device for device in one.get("/rest/config/devices") if device["deviceID"] != own]
    assert others and all(device["paused"] for device in others)
    desktop.choose_in_tray("Resume syncing")
    wait_for("syncing to resume", lambda: app.events("tray")[-1]["kind"] == "Idle")
    try:
        desktop.choose_in_tray("Quit")
    except Exception as error:  # noqa: BLE001 - the application may be gone before it answers
        assert "NoReply" in str(error), error
    assert app.process.wait(timeout=10) == 0
    wait_for("the icon to disappear", lambda: not desktop.tray_items())


@check("checks", on_linux)
def without_a_tray(test):
    """Without a tray host the window is minimized and never hidden; a host that comes is used."""
    one, _two = test.small_folders()
    desktop = test.desktop
    desktop.stop_watcher()
    try:
        app = test.ready(one)
        test.close_window(app, "minimized")
        wait_for("a minimized window", desktop.is_minimized)
        mark = app.mark()
        app.second()
        app.wait("window", mark, state="shown")
        wait_for("the restored window", lambda: not desktop.is_minimized() and desktop.window(app))
        test.screenshot("restored")
    finally:
        desktop.start_watcher()
    test.close_window(app)
    wait_for("the window to disappear", lambda: not desktop.window(app))
    desktop.tray_item()


@check("checks", on_linux)
def hidden_start_before_the_tray(test):
    """At login the application can be faster than the desktop panel."""
    one = test.syncthing()
    desktop = test.desktop
    desktop.stop_watcher()
    try:
        app = test.app(one, "--hidden")
        time.sleep(3)
    finally:
        desktop.start_watcher()
    app.wait("window", state="hidden")
    desktop.tray_item()
    assert not desktop.window(app)


@check("checks", on_linux)
def login(test):
    """What a desktop starts at login, before Syncthing and the tray are there. The program is in a
    directory whose name needs the rules of a desktop entry, but has no %: GLib does not find such a program."""
    one = test.syncthing()
    program = test.dir / "a b\\$HOME `f` \"c\"" / "avoska"
    program.parent.mkdir()
    shutil.copy2(test.options.mcp_app, program)
    mcp = Mcp()
    app = test.app(one, binary=program, more_env=mcp.env)
    app.wait("ready", port=one.port)
    save_settings(app, mcp.connect(), AT_LOGIN)
    app.stop()
    one.stop()
    desktop = test.desktop
    entry = autostart_file(desktop)
    run(["desktop-file-validate", str(entry)])
    icon = re.search("^Icon=(.*)$", entry.read_text(encoding="utf-8"), re.M)[1]
    assert Path(icon).read_bytes() == (ROOT / "ui/icons/app.png").read_bytes()

    def started():
        return [process for process in psutil.process_iter(["exe"]) if process.info["exe"] == str(program)]
    test.at_end.append(lambda: [stop_tree(process) for process in started()])
    desktop.stop_watcher()
    try:
        # Only the entry says which Syncthing and instance it is and that there is no window.
        subprocess.run(["gio", "launch", str(entry)], env=desktop.env | {"AVOSKA_LANGUAGE": "en"}, check=True, timeout=20,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        process, = wait_for("the application", started)
        time.sleep(3)
        assert not desktop.window(None) and not desktop.is_minimized()
    finally:
        desktop.start_watcher()
    wait_for("the tray icon", desktop.tray_items, 40)
    assert "Syncthing is not running" in desktop.tray_menu(), desktop.tray_menu()
    one.start()
    wait_for("the connection", lambda: "Up to date" in desktop.tray_menu(), 60)
    assert not desktop.window(None) and process.is_running()


@check("checks", on_linux)
def notification(test):
    """One notification when a folder starts to fail."""
    one, _two = test.small_folders()
    app = test.ready(one)
    (test.dir / "files/.stfolder").rename(test.dir / "marker")
    for _ in range(2):
        one.scan("family", has_error=True)
    app.wait("tray", kind="Error")
    time.sleep(1)
    lines = [json.loads(line) for line in test.desktop.notifications.read_text().splitlines()
             if line.startswith("{")]
    ours = [line for line in lines if "Family archive" in line["title"]]
    assert len(ours) == 1 and ours[0]["text"], lines
    test.screenshot("error")


@check("checks", on_linux)
def accessibility(test):
    """The window as assistive technology sees it."""
    from gi.repository import GLib
    desktop = test.desktop
    one, two = test.small_folders()

    def set_reader(on):
        desktop.call("org.a11y.Bus", "/org/a11y/bus", "org.freedesktop.DBus.Properties", "Set",
                     GLib.Variant("(ssv)", ("org.a11y.Status", "IsEnabled", GLib.Variant("b", on))))

    def probe(*arguments):
        return json.loads(run(["/usr/bin/python3", str(TOOLS / "atspi_probe.py"), *arguments], desktop.env))

    def focused_by(key):
        """What the screen reader is told to read after a key."""
        watch = subprocess.Popen(["/usr/bin/python3", str(TOOLS / "atspi_probe.py"), "watch", "2"], env=desktop.env,
                                 stdout=subprocess.PIPE, text=True)
        assert watch.stdout.readline().strip() == "READY"
        desktop.key(key)
        events = json.loads(watch.communicate(timeout=20)[0])
        focused = [event["name"] for event in events if event["type"] == "object:state-changed:focused"
                   and event["detail"]]
        test.result.setdefault("focus", []).append([key, focused])
        return focused

    set_reader(True)
    try:
        app = test.ready(one, focus=True)
        elements = {(element["role"], element["name"]): element for element in probe("dump")}
        (test.output / f"{test.name}-tree.json").write_text(json.dumps(list(elements.values()), indent=1))
        for role, name in (("table", "Folders and devices"), ("button", "Family archive"), ("button", "Laptop"),
                           ("button", "Pause syncing"), ("button", "Settings"), ("button", "Add folder"),
                           ("page tab", "Folders"), ("page tab", "Devices")):
            assert (role, name) in elements, f"no {role} {name!r}"
        assert elements["button", "Laptop"]["description"] == "Online"
        assert elements["button", "Family archive"]["description"].startswith("Up to date, ")
        for name, checked, description in (("Family archive, Laptop", True, "Up to date"),
                                           ("Local notes, Laptop", False, "Not shared")):
            cell = elements["check box", name]
            assert "checkable" in cell["states"] and "read_only" not in cell["states"], cell
            assert cell["description"] == description, cell
            assert ("checked" in cell["states"]) == checked, cell

        # On Wayland the window gets the keyboard with the first key, which is focus news of its own.
        press(desktop, app, "Left", "cursor", row=1, column=0)
        assert focused_by("Right") == ["Family archive, Laptop"]
        assert focused_by("Up") == ["Laptop"]
        press(desktop, app, "Return", "dialog", kind="Device")
        dialog = {(element["role"], element["name"]): element for element in probe("dump")}
        assert ("landmark", "Laptop") in dialog, sorted(dialog)
        assert dialog["entry", "Device ID"]["text"] == two.id()
        assert dialog["check box", "Family archive"]["description"] == "Up to date"
        press(desktop, app, "Escape", "dialog", kind="None")
        assert focused_by("Down") == ["Family archive, Laptop"]

        # Connecting: the pages are tabs, a request has the whole ID and a checkbox.
        three = test.syncthing("three")
        three.request("POST", "/rest/config/devices", {"deviceID": one.id(), "addresses": [
            f"tcp://127.0.0.1:{one.listen_port}"]})
        app.wait("asked", seconds=60)
        for _ in range(2):  # over the button for a new folder
            desktop.key("shift+Tab")
        press(desktop, app, "Return", "dialog", kind="ConnectNear")
        dialog = {(element["role"], element["name"]): element for element in probe("dump")}
        assert "selected" in dialog["page tab", "Nearby"]["states"], dialog["page tab", "Nearby"]
        assert ("landmark", "Connect a device") in dialog and ("page tab", "My ID") in dialog, sorted(dialog)
        assert focused_by("Tab") == ["Enter ID"]
        press(desktop, app, "Return", "dialog", kind="ConnectCode")
        assert ("entry", "Device ID") in {(element["role"], element["name"]) for element in probe("dump")}
        press(desktop, app, "Escape", "dialog", kind="None")
        name = one.get("/rest/cluster/pending/devices")[three.id()]["name"]
        probe("act", "Inbox")
        app.wait("dialog", kind="Inbox")
        dialog = {(element["role"], element["name"]): element for element in probe("dump")}
        assert ("list box", "Requests") in dialog and ("button", name) in dialog, sorted(dialog)
        press(desktop, app, "Return", "dialog", kind="Request")
        dialog = {(element["role"], element["name"]): element for element in probe("dump")}
        assert dialog["entry", "Device ID"]["text"] == three.id(), dialog["entry", "Device ID"]
        assert "checked" not in dialog["check box", "Decline permanently"]["states"]
        press(desktop, app, "Escape", "dialog", kind="None")
        for _ in range(2):  # back to the table
            desktop.key("Tab")
        # Return on a cell changes the share, after a question.
        press(desktop, app, "Return", "dialog", kind="StopShare")
        dialog = {(element["role"], element["name"]): element for element in probe("dump")}
        assert ("landmark", "Stop sharing?") in dialog, sorted(dialog)
        assert "checked" not in dialog["check box", "Do not show further offers of this folder"]["states"]
        press(desktop, app, "Escape", "dialog", kind="None")
        press(desktop, app, "Left", "cursor", row=1, column=0)

        open_files(desktop, app)
        elements = {(element["role"], element["name"]): element for element in probe("dump")}
        documents = elements["check box", "Documents"]
        assert {"checkable", "checked", "enabled"} <= set(documents["states"]), documents
        assert documents["description"] == "Level 1"
        assert not {"enabled", "sensitive"} & set(elements["button", "Apply"]["states"]), "Apply is not disabled"

        events = probe("act", "readme.txt")
        changed = [event for event in events if event["type"] == "object:state-changed:checked"]
        assert [(event["name"], event["detail"]) for event in changed] == [("readme.txt", 0)], events
        app.wait("check", check=0)
        assert any(event["type"] == "object:state-changed:enabled" and event["name"] == "Apply" and event["detail"]
                   for event in events), "Apply did not become enabled"

        assert focused_by("Down") == ["Photos"]
        # A gap of the Slint stack on Linux, recorded and not hidden.
        test.result["rows_expose_expandable"] = "expandable" in documents["states"]
    finally:
        set_reader(False)


@check("checks", lambda kind: not on_linux(kind))
def native_accessibility(test):
    """The same on Windows and macOS: names, and the check state of a cell and of a file."""
    one, _two = test.small_folders()
    app = test.ready(one, focus=True)

    def read(part, *wanted):
        deadline = time.monotonic() + 30
        for reads in range(1, 100):
            elements = native_elements(app, test.desktop.window(app))
            path = test.output / f"{test.name}-{part}.json"
            path.write_text(json.dumps(elements, indent=1), encoding="utf-8")
            # The first of a name: the dialog comes after the window.
            names = {element["name"]: element for element in reversed(elements)}
            missing = set(wanted) - set(names)
            if not missing or time.monotonic() > deadline:
                break
            time.sleep(0.5)
        test.result[f"{part}_reads"] = reads
        errors = {element["error"] for element in elements if element.get("error")}
        assert not missing, f"not found: {missing}; errors of the elements: {errors or None}"
        return names

    checkbox = "ControlType.CheckBox" if sys.platform == "win32" else "AXCheckBox"

    def is_checked(element):
        assert element["role"] == checkbox, element
        states = {"On": True, "1": True, "True": True, "Off": False, "0": False, "False": False}
        assert str(element["checked"]) in states, f"no check state: {element}"
        return states[str(element["checked"])]

    shared, own = "Family archive, Laptop", "Local notes, Laptop"
    names = read("table", "Family archive", "Laptop", "Pause syncing", "Add folder", shared, own)
    assert is_checked(names[shared]) and not is_checked(names[own]), (names[shared], names[own])
    # AccessKit gives Windows the FullDescription property, which the client in PowerShell does not know.
    test.result["descriptions_read"] = sys.platform == "darwin"
    if sys.platform == "darwin":
        assert [names[name]["help"] for name in (shared, own)] == ["Up to date", "Not shared"], names[shared]
    open_files(test.desktop, app)
    names = read("dialog", "Documents", "readme.txt", "Refresh the files", "Apply")
    assert names["Apply"]["enabled"] is False, names["Apply"]
    assert is_checked(names["readme.txt"]), names["readme.txt"]


@check("checks", lambda kind: kind == "win32")
def windows_tray_icon(test):
    one = test.syncthing()
    before = windows_tray_buttons()
    app = test.app(one, "--hidden")
    app.wait("window", state="hidden")
    wait_for("the icon in the notification area", lambda: windows_tray_buttons() > before)
    assert not test.desktop.window(app)


@check("checks", on_x11)
def folder_dialog(test):
    """The system dialog (zenity here, there is no portal) returns the chosen folder."""
    one, _two = test.small_folders()
    app = test.ready(one, focus=True)
    desktop = test.desktop
    picked = test.dir / "picked"
    picked.mkdir()
    desktop.key("shift+Tab")  # from the table to the button for a new folder
    press(desktop, app, "space", "dialog", kind="AddFolder")
    desktop.key("Tab")  # from the field for the path to the button next to it
    desktop.key("space")
    dialog = wait_for("the dialog", lambda: run(
        ["xdotool", "search", "--onlyvisible", "--class", "zenity"], desktop.env, check=False).split())[-1]
    run(["xdotool", "windowactivate", "--sync", dialog], desktop.env)
    time.sleep(0.5)
    test.screenshot("dialog")
    # Pasted, because the completion of the dialog changes text while it is typed.
    desktop.clipboard_write(str(picked))
    for key in ("slash", "ctrl+a", "ctrl+v"):
        desktop.key(key)
    time.sleep(0.5)
    test.screenshot("chosen")
    desktop.key("Return")
    app.wait("picked")
    desktop.key("shift+Tab")
    desktop.key("Return")
    wait_for("the new folder", lambda: any(
        folder["path"] == str(picked) for folder in one.get("/rest/config/folders")))


# Measurements


def memory_bytes(process):
    """Memory of one process without the full size of shared pages."""
    if LINUX:
        return process.memory_full_info().pss
    if sys.platform == "win32":
        return process.memory_full_info().uss
    # ri_phys_footprint of proc_pid_rusage, which Activity Monitor shows.
    import ctypes
    usage = (ctypes.c_uint64 * 12)()
    library = ctypes.CDLL("/usr/lib/libSystem.B.dylib", use_errno=True)
    if library.proc_pid_rusage(process.pid, 0, ctypes.byref(usage)):
        raise OSError(ctypes.get_errno(), "proc_pid_rusage")
    return usage[9]


def sample(root, settle, seconds):
    """Processor time and memory of a process tree over some time."""
    time.sleep(settle)
    root = psutil.Process(root.pid)
    family = [root, *root.children(recursive=True)]

    def processor():
        return sum(sum(process.cpu_times()[:2]) for process in family)

    def switches():
        # Of all threads: the counters of the process itself are only those of its main thread.
        files = [path for process in family for path in Path(f"/proc/{process.pid}/task").glob("*/status")]
        return sum(int(re.search(r"^voluntary_ctxt_switches:\s*(\d+)", path.read_text(), re.M)[1]) for path in files)

    memory, resident = [], []
    started, cpu, wakes = time.monotonic(), processor(), switches() if LINUX else 0
    while time.monotonic() - started < seconds:
        time.sleep(1)
        memory.append(sum(memory_bytes(process) for process in family))
        resident.append(sum(process.memory_info().rss for process in family))
    elapsed = time.monotonic() - started
    result = {"processes": len(family), "seconds": round(elapsed, 1),
              "cpu_percent": round(100 * (processor() - cpu) / elapsed, 3),
              "memory_mb": round(statistics.median(memory) / 1e6, 1),
              "resident_mb": round(statistics.median(resident) / 1e6, 1)}
    if LINUX:
        result["wakeups_per_minute"] = round((switches() - wakes) / elapsed * 60, 1)
    return result


def idle_sample(test, one, app, phase):
    options = test.options
    result = sample(app.process, options.settle, options.seconds)
    result["syncthing"] = sample(one.process, 0, min(options.seconds, 30))
    test.result[phase] = result
    return result


@check("checks")
def idle_quick(test):
    """A short look for a busy loop. The limits are checked by the measure suite."""
    one, _two = test.small_folders()
    app = test.ready(one)
    test.screenshot("window")
    result = test.result["window"] = sample(app.process, 5, 20)
    assert result["cpu_percent"] < 2, result


@check("measure")
def idle(test):
    """Window open, then in the tray, with nothing to sync."""
    one, _two = test.small_folders()
    options = test.options
    test.result["syncthing_alone"] = sample(one.process, options.settle, options.seconds)
    app = test.ready(one)
    test.screenshot("window")
    phases = [idle_sample(test, one, app, "window")]
    # From the table back to the tabs, over the buttons between them.
    test.desktop.activate(app)
    for key in ("shift+Tab",) * 6:
        test.desktop.key(key)
    press(test.desktop, app, "Return", "tab", tab="History")
    test.screenshot("history")
    phases.append(idle_sample(test, one, app, "history"))
    test.close_window(app)
    phases.append(idle_sample(test, one, app, "tray"))
    for result in phases:
        assert result["processes"] == 1, "the application has started other processes"
        assert result["cpu_percent"] <= CPU_LIMIT and result["memory_mb"] <= MEMORY_LIMIT, result


@check("measure")
def during_sync(test):
    """The other device sends random data at a limited rate. No limits, only numbers."""
    one, two = test.syncthing("one"), test.syncthing("two")
    connect(one, two)
    one.request("PATCH", "/rest/config/options", {"maxRecvKbps": 512, "limitBandwidthInLan": True})
    source = test.dir / "source"
    source.mkdir()
    for number in range(test.options.sync_mib // 4):
        (source / f"{number:03}.bin").write_bytes(os.urandom(4 << 20))
    two.add_folder("big", "Big files", source, [one.id()])
    two.wait_idle("big", 300)
    app = test.app(one)
    app.wait("ready", port=one.port)
    one.add_folder("big", "Big files", test.dir / "target", [two.id()])
    wait_for("the sync to start", lambda: one.status("big").get("state") == "syncing", 60)
    app.wait("tray", kind="Syncing")
    for phase in ("window", "tray"):
        if phase == "tray":
            test.close_window(app)
        test.result[phase] = sample(app.process, min(10, test.options.settle), test.options.seconds)
        test.result[phase]["syncthing"] = sample(one.process, 0, min(10, test.options.seconds))
        assert one.status("big")["needBytes"] > 0, "the sync ended too early for a valid measurement"
        if phase == "window":
            test.screenshot("window")


@check("measure", on_linux)
def twenty_cycles(test):
    one, _two = test.small_folders()
    app = test.ready(one)
    cycles(test, app, 20)
    memory = test.result["hidden_memory_mb"]
    assert memory[-1] - memory[1] <= 2, f"memory grows: {memory}"
    test.result["after"] = sample(app.process, min(10, test.options.settle), min(30, test.options.seconds))
    assert test.result["after"]["cpu_percent"] <= CPU_LIMIT, test.result["after"]


def wait_for_first_scan(one, folders):
    """Syncthing scans every folder after its start. That must be over before a measurement."""
    started = psutil.Process(one.process.pid).create_time()

    def scanned():
        stats = one.get("/rest/stats/folder")
        times = [datetime.fromisoformat(stats[folder]["lastScan"]).timestamp() for folder in folders]
        return min(times) >= int(started)
    wait_for("the scan after the start of Syncthing", scanned, 7200, 1)
    for folder in folders:
        one.wait_idle(folder, 7200)


def make_big_folder(one, directory, files):
    """`files` empty files in 100 x 20 directories, and as many in one flat directory."""
    tree, flat = directory / "tree", directory / "flat"
    per_directory = max(1, files // 2000)
    for number in range(100 * 20):
        path = tree / f"d{number // 20:03}/s{number % 20:02}"
        path.mkdir(parents=True, exist_ok=True)
        for at in range(per_directory):
            (path / f"f{at:03}.dat").touch()
    (flat / "all").mkdir(parents=True, exist_ok=True)
    for at in range(files):
        (flat / f"all/file-{at:06}.dat").touch()
    for folder, label, path in (("tree", "A tree", tree), ("flat", "Flat", flat)):
        one.add_folder(folder, label, path)
        one.wait_idle(folder, 7200)


class Latency:
    """Asks the UI thread for something small again and again and keeps the times."""

    def __init__(self, mcp):
        self.mcp, self.times, self.done = mcp, [], threading.Event()

    def __enter__(self):
        self.thread = threading.Thread(target=self.ask)
        self.thread.start()
        return self

    def ask(self):
        while not self.done.is_set():
            self.times.append(timed(lambda: self.mcp.call("list_windows")))
            time.sleep(0.02)

    def __exit__(self, *_):
        self.done.set()
        self.thread.join()


def timed(task):
    started = time.monotonic()
    task()
    return round((time.monotonic() - started) * 1000, 1)


def summary(times):
    ordered = sorted(times)
    return {"count": len(ordered), "median_ms": statistics.median(ordered),
            "p99_ms": ordered[min(len(ordered) - 1, int(len(ordered) * 0.99))], "max_ms": ordered[-1]}


def load_directory(app, mcp, label, action="Expand"):
    """Splits the time from the click to the rows into the request and the rest."""
    mark = app.mark()
    with Latency(mcp) as latency:
        clicked = time.time() * 1000
        mcp.act(label, action)
        browsed = app.wait("browsed", mark, seconds=300)
        time.sleep(0.5)
    # The last one: the first says that the directory is loading.
    rows = [event for event in app.events("tree") if event["time_ms"] >= clicked][-1]
    assert rows["time_ms"] >= browsed["time_ms"], "the rows are late"
    return {"entries": browsed["entries"], "request_ms": browsed["request_ms"],
            "app_ms": round(rows["time_ms"] - clicked - browsed["request_ms"]), "ui_latency": summary(latency.times)}


@check("measure")
def big_folder(test):
    """200 000 files as a tree and in one directory: opening and scrolling."""
    options = test.options
    directory = Path(options.big_folder) if options.big_folder else test.dir / "big"
    one = test.syncthing(directory=directory / "syncthing")
    one.timeout = 600
    if not any(folder["id"] == "flat" for folder in one.get("/rest/config/folders")):
        test.result["fixture_seconds"] = round(timed(lambda: make_big_folder(one, directory, options.files)) / 1000)
    wait_for_first_scan(one, ("tree", "flat"))
    scale = {"SLINT_SCALE_FACTOR": str(options.scale)} if options.scale != 1 else {}
    if scale and test.desktop.kind == "x11":
        scale["SLINT_FULLSCREEN"] = "1"
    app, mcp = test.mcp_app(one, more_env=scale)
    mcp.open_files(app, "A tree")
    app.wait("tree", seconds=120)
    def window_pixels():
        from PIL import Image
        path = test.output / f"{test.name}-window.png"
        mcp.screenshot(path)
        with Image.open(path) as shot:
            return shot.size
    if options.scale != 1:
        fill_large_screen(test.desktop, app, mcp, window_pixels)
    test.result["window_pixels"] = window_pixels()
    first = app.wait("browsed")
    test.result["start"] = {key: first[key] for key in ("entries", "request_ms")}
    test.result["root"] = load_directory(app, mcp, "Refresh the files", "Default_")
    process = psutil.Process(app.process.pid)
    # Two that are in view without scrolling; all have the same number of entries.
    test.result["middle"] = load_directory(app, mcp, "d002")
    test.result["leaf"] = load_directory(app, mcp, "s03")

    mark = app.mark()
    mcp.open_files(app, "Flat")
    app.wait("tree", mark, seconds=120, rows=1)
    test.result["flat"] = load_directory(app, mcp, "all")
    assert test.result["flat"]["entries"] == options.files
    test.result["flat"]["memory_mb"] = round(memory_bytes(process) / 1e6, 1)
    files = mcp.find("Files")
    cpu = sum(process.cpu_times()[:2])
    test.result["wheel"] = summary([timed(lambda: mcp.scroll(files, -120)) for _ in range(300)])
    test.result["wheel"]["cpu_seconds"] = round(sum(process.cpu_times()[:2]) - cpu, 2)
    mcp.screenshot(test.output / f"{test.name}-scrolled.png")
    mcp.click(middle_row(mcp))  # a click gives the keyboard to the list
    app.wait("tree-focus", focus=True)
    keys = []
    for key, row in (("End", options.files), ("Home", 0), *[("PageDown", None)] * 100):
        if key == "PageDown" and event["row"] == options.files:
            break  # the end of a folder smaller than the default
        mark = app.mark()
        keys.append(timed(lambda: mcp.key(key)))
        event = app.wait("row", mark, **({} if row is None else {"row": row}))
        keys.append(timed(lambda: mcp.call("list_windows")))
        if row is not None:
            mcp.find("all" if row == 0 else f"file-{options.files - 1:06}.dat")
    mcp.find(f"file-{event['row'] - 1:06}.dat")
    test.result["keys"] = summary(keys)
    test.result["memory_mb"] = round(memory_bytes(process) / 1e6, 1)
    latencies = {part: test.result[part] for part in ("wheel", "keys")}
    latencies |= {part: test.result[part]["ui_latency"] for part in ("root", "middle", "leaf", "flat")}
    # The small directories open too fast for a percentile: it would be their maximum.
    small = ("root", "middle", "leaf")
    slow = {part: times for part, times in latencies.items() if times["max_ms"] >= LATENCY_MAX
            or part not in small and times["p99_ms"] >= LATENCY_P99}
    assert not slow, f"the window was not responsive: {slow}"


def fill_large_screen(desktop, app, mcp, window_pixels):
    if desktop.kind == "wayland":
        desktop.fill_screen(app)
    try:
        wait_for("the window to fill the 4K screen", lambda: window_pixels() == LARGE_SCREEN)
    except AssertionError as error:
        state = {"window": window_pixels(), "screen": desktop.screen_size(),
                 "properties": mcp.call("get_window_properties", windowHandle=mcp.window)}
        if desktop.kind == "wayland":
            state["compositor"] = run(["labwc", "--version"], desktop.env).strip()
        raise AssertionError(f"{error}: {state}") from error


def middle_row(mcp):
    """The name of a row that is surely in view: the rows at the edges can be clipped."""
    query = [{"matchDescendants": True}, {"matchElementAccessibleRole": "Checkbox"}]
    found = mcp.call("query_element_descendants", elementHandle=mcp.find("Files"), queryStack=query, findAll=True)
    middle = found["elementHandles"][len(found["elementHandles"]) // 2]
    return mcp.call("get_element_properties", elementHandle=middle)["accessibleLabel"]


# The runner


def open_desktop(kind, output, size):
    if kind == "none":
        return NoDesktop(output)
    return LinuxDesktop(kind, output, size) if LINUX else Desktop(output)


def run_checks(options, kind, results):
    output = Path(options.output) / options.suite / kind
    output.mkdir(parents=True, exist_ok=True)
    size = LARGE_SCREEN if options.scale != 1 else (1280, 800)
    for name, function, only in REST if kind == "none" else CHECKS[options.suite]:
        if options.only and name not in options.only:
            continue
        if not only(kind):
            print(f"SKIPPED  {kind:8} {name}: not made for this session")
            continue
        folder = output / name
        folder.mkdir(exist_ok=True)
        started = time.monotonic()
        status, reason, test, screen = "passed", None, None, None
        try:
            with open_desktop(kind, folder, size) as desktop:
                test = Context(options, desktop, folder, name)
                screen = desktop.screen_size()
                try:
                    function(test)
                except Exception:
                    with contextlib.suppress(Exception):  # the first error is the one to report
                        test.screenshot("failed")
                    raise
                finally:
                    test.close()
        except Blocked as error:
            status, reason = "blocked", str(error)
        except Exception as error:  # noqa: BLE001 - one failed check must not stop the others
            status, reason = "failed", f"{type(error).__name__}: {error}"
            (folder / "traceback.txt").write_text(traceback.format_exc(), encoding="utf-8")
        result = {"check": name, "session": kind, "status": status, "reason": reason,
                  "seconds": round(time.monotonic() - started, 1), "result": test.result if test else {},
                  "screen": screen}
        results.append(result)
        if status == "blocked" and (kind, name) in ACCEPTED_BLOCKS:
            status = result["status"] = "accepted"
            reason = result["reason"] = f"{ACCEPTED_BLOCKS[kind, name]} ({reason})"
        print(f"{status.upper():8} {kind:8} {name} ({result['seconds']} s)" + (f": {reason}" if reason else ""),
              flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--suite", choices=CHECKS, default="checks")
    parser.add_argument("--session", choices=("none", *(("x11", "wayland") if LINUX else (sys.platform,))),
                        help="the default is all; `none` has the checks without a window")
    parser.add_argument("--only", nargs="+", help="names of checks")
    parser.add_argument("--app", type=Path, default=ROOT / "target/release" / EXE)
    parser.add_argument("--mcp-app", type=Path, default=ROOT / "target/e2e/release" / EXE)
    parser.add_argument("--output", default=ROOT / "out/e2e")
    parser.add_argument("--cycles", type=int, default=3, help="hide and show cycles in the checks suite")
    parser.add_argument("--settle", type=float, default=30, help="seconds before a sample")
    parser.add_argument("--seconds", type=float, default=120, help="seconds of a sample")
    parser.add_argument("--sync-mib", type=int, default=192, help="data for the sync measurement")
    parser.add_argument("--files", type=int, default=200_000, help="files in each big folder")
    parser.add_argument("--big-folder", help="keep the big folders here and use them again")
    parser.add_argument("--scale", type=float, default=1, help="Linux only; another scale uses a 3840x2160 screen")
    options = parser.parse_args()
    if options.session == "none" and options.suite != "checks":
        parser.error("--session none belongs to the suite checks")
    known = CHECKS[options.suite] + (REST if options.suite == "checks" else [])
    unknown = set(options.only or ()) - {name for name, *_ in known}
    if unknown:
        parser.error(f"no such check in the suite {options.suite}: {', '.join(sorted(unknown))}")
    if options.scale != 1 and not LINUX:
        parser.error("--scale needs a screen of its own, which only Linux has")
    # So that everything started here is also stopped when a job is cancelled.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit("terminated"))
    results = []
    kinds = [options.session] if options.session else ["x11", "wayland"] if LINUX else [sys.platform]
    if options.suite == "checks" and not options.session:
        kinds.insert(0, "none")
    for kind in kinds:
        run_checks(options, kind, results)
    report = {"system": platform.platform(), "processors": os.cpu_count(), "suite": options.suite,
              "syncthing": json.loads((TOOLS / "syncthing-version.json").read_text())["version"],
              "app_bytes": options.app.stat().st_size if options.app.exists() else None, "results": results}
    path = Path(options.output) / options.suite / "results.json"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(report, indent=1, ensure_ascii=False), encoding="utf-8")
    print(path)
    if not results:
        sys.exit("no check was run")
    # A blocked check proves nothing, so it is not a success either.
    sys.exit(any(result["status"] in ("failed", "blocked") for result in results))


if __name__ == "__main__":
    main()
