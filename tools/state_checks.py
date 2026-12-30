"""Checks of the history, conflicts and problems of folders in the window. The other device is an
unmodified Syncthing, which gets the version of the check."""
import json
import os
import re
import time
import unicodedata

from mcp_client import Gone
from share_checks import done
from sync_pair import Pair, delete, move, tree, with_each_version, write
from syncthing_fixture import wait_for

STATE_CHECKS = []


def state_check(function):
    STATE_CHECKS.extend(with_each_version(function))
    return function


def texts_of(mcp, kind):
    """(label, description) of the elements of this type, from the top. Syncthing on macOS gives the names
    in the other Unicode form."""
    found = mcp.call("query_element_descendants", elementHandle=mcp.root(), findAll=True, queryStack=[
        {"matchDescendants": True}, {"matchElementTypeName": kind}]).get("elementHandles", [])
    properties = [mcp.call("get_element_properties", elementHandle=element) for element in found]
    return [tuple(unicodedata.normalize("NFC", it.get(key, ""))
                  for key in ("accessibleLabel", "accessibleDescription")) for it in properties]


def expect_changes(mcp, *expected):
    """The newest lines of the history: a file and the beginning of what is said about it."""
    seen = []

    def reached():
        try:
            seen[:] = texts_of(mcp, "ChangeItem")[:len(expected)]
        except Gone:
            return False
        return len(seen) == len(expected) and all(
            line[0] == file and line[1].startswith(text) for line, (file, text) in zip(seen, expected))
    wait_for(lambda: f"the history {expected}, last seen {seen}", reached, 60)


def expect_in_row(mcp, label, text):
    seen = []

    def reached():
        try:
            seen[:] = [mcp.properties(label).get("accessibleDescription", "")]
        except Gone:
            return False
        return text in seen[0]
    wait_for(lambda: f"{text!r} in the row {label}, last seen {seen}", reached, 60)


@state_check
def history_in_the_window(test, version):
    """Each change of a file, by whom and where, as long as Syncthing runs."""
    pair = Pair(test, version)
    folder = pair.folder("notes")
    write(folder.there / "deep/first.txt", "before the application")
    folder.expect_same_as(folder.there)
    pair.open_window()
    mcp = pair.mcp
    mcp.click("History")
    expect_changes(mcp, ("first.txt", "Folder notes/deep · changed on Laptop, "))
    write(folder.here / "Отчёт & more.txt", "here")
    folder.expect_same_as(folder.here)
    expect_changes(mcp, ("Отчёт & more.txt", "Folder notes · changed here, "))
    mcp.screenshot(test.output / f"{test.name}.png")
    delete(folder.there / "deep/first.txt")
    folder.expect_same_as(folder.there)
    expect_changes(mcp, ("first.txt", "Folder notes/deep · deleted on Laptop, "),
                   ("Отчёт & more.txt", "Folder notes · changed here, "))
    # Nothing of it is kept by the application.
    pair.one.stop()
    pair.app.wait("connection", state="NotRunning")
    mark = pair.app.mark()
    pair.one.start()
    mcp.click("Retry")
    pair.app.wait("ready", mark)
    assert not texts_of(mcp, "ChangeItem")


@state_check
def conflict_in_the_window(test, version):
    """Both versions are shown and stay as they are. A hidden conflict stays hidden."""
    pair = Pair(test, version)
    folder = pair.folder("docs")
    write(folder.here / "in/plan.txt", "the first version")
    folder.expect_same_as(folder.here)
    pair.open_window()
    app, mcp = pair.app, pair.mcp
    pair.link.cut()
    pair.wait_connected(False)
    contents = b"changed here", b"changed there, longer"
    for directory, content in zip((folder.here, folder.there), contents):
        write(directory / "in/plan.txt", content)
    folder.scan()
    pair.link.restore()
    pair.wait_connected()
    folder.expect_conflict("in/plan.txt", contents, {"in": None})
    files = tree(folder.here)
    copy, = [name for name in files if ".sync-conflict-" in name]
    times = {name: os.stat(folder.here / name).st_mtime_ns for name in files}

    expect_in_row(mcp, "Folder docs", "Two versions")
    mcp.screenshot(test.output / f"{test.name}-table.png")
    mark = app.mark()
    mcp.click("Details")
    app.wait("dialog", mark, kind="Conflict")
    app.wait("versions", mark)
    shown = {name for name, _ in texts_of(mcp, "VersionItem")}
    for path in ("in/plan.txt", copy):
        name, size = path.rpartition("/")[2], files[path][0]
        assert any(re.fullmatch(re.escape(name) + rf", \d{{4}}-\d\d-\d\d, \d\d:\d\d · {size} B", text)
                   for text in shown), f"{name}: {shown}"
    mcp.screenshot(test.output / f"{test.name}-dialog.png")
    mark = app.mark()
    mcp.click("Hide message")
    app.wait("conflicts-hidden", mark, ok=True)
    app.wait("dialog", mark, kind="None")
    app.wait("tray", mark, kind="Idle")
    assert not mcp.find_all("Details")
    app.stop()
    pair.open_window()
    app, mcp = pair.app, pair.mcp
    pair.one.scan(folder.id)
    time.sleep(1)
    assert "Two versions" not in mcp.properties("Folder docs").get("accessibleDescription", "")
    assert tree(folder.here) == files, "the application has changed the files"
    assert times == {name: os.stat(folder.here / name).st_mtime_ns for name in files}
    # The dialog of the files marks the copy, also when it is hidden.
    pair.show(folder)
    mcp.act("in", action="Expand")
    label = pair.row(copy.rpartition("/")[2])
    assert "conflict copy" in mcp.properties(label)["accessibleDescription"]


@state_check
def folder_that_is_away(test, version):
    """A folder whose disk is away: the reason, another look, and its new place."""
    moved, empty = test.dir / "moved", test.dir / "empty"
    empty.mkdir()
    pair = Pair(test, version)
    folder = pair.folder("docs")
    write(folder.here / "a.txt", "text")
    folder.expect_same_as(folder.here)
    before = pair.seed_configuration(folder)
    picked = test.dir / "picked"
    pair.open_window(AVOSKA_E2E_PICK_FOLDER=str(picked))
    app, mcp = pair.app, pair.mcp
    move(folder.here, moved)
    pair.one.scan(folder.id, has_error=True)
    app.wait("tray", kind="Error")
    mark = app.mark()
    mcp.click("Details")
    app.wait("dialog", mark, kind="Problem")
    mcp.screenshot(test.output / f"{test.name}.png")
    mark = app.mark()
    mcp.click("Check again")
    app.wait("checked", mark, ok=False)

    # Neither is the folder: one directory is not there, the other one is empty.
    for directory in (None, empty):
        if directory:
            move(directory, picked)
        mark = app.mark()
        mcp.click("Choose directory…")
        app.wait("folder", mark, action="move", ok=False)
        assert not pair.configuration_changes(before)
    assert tree(picked) == {}
    move(picked, empty)
    move(moved, picked)
    done(pair, "move", mcp.click, "Choose directory…")
    app.wait("dialog", mark, kind="None")
    place, = pair.configuration_changes(before)
    assert place == f"/folders/{folder.id}/path", place
    folder.here = picked
    write(picked / "b.txt", "after the move")
    folder.expect_same_as(picked)

    # The disk comes back by itself.
    move(picked, moved)
    pair.one.scan(folder.id, has_error=True)
    mark = app.mark()
    mcp.click("Details")
    app.wait("dialog", mark, kind="Problem")
    move(moved, picked)
    mcp.click("Check again")
    app.wait("checked", mark, ok=True)
    app.wait("dialog", mark, kind="None")
    folder.expect_same_as(picked)
    if test.desktop.kind in ("x11", "wayland"):
        lines = [json.loads(line) for line in test.desktop.notifications.read_text().splitlines()
                 if line.startswith("{")]
        assert len([line for line in lines if "Folder docs" in line["title"]]) == 2, lines
