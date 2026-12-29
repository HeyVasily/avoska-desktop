"""Checks that a folder controlled through the window really syncs with an unmodified Syncthing.

Every check gets the version of the Syncthing on the other device; `sync_pair` has the two devices."""
import os
from pathlib import Path

from sync_pair import Pair, SharedFolder, delete, move, tree, with_each_version, write
from syncthing_fixture import wait_for

SYNC_CHECKS = []
BLOCK = 128 << 10  # the smallest block of Syncthing
SIZES = (0, 1, BLOCK - 1, BLOCK, BLOCK + 1, 2 * BLOCK, (3 << 20) + 7)
# Allowed on Linux, Windows and macOS. No two of them differ only in case.
NAMES = ("with  two spaces.txt", " leading space.txt", "Отчёт — Ünï ✓ 日本 🙂.txt", "no suffix", ".hidden",
         "#hash.txt", "!not.txt", "[ab] {c,d}.txt", "(d)100% %41 & 'it' $HOME `x`;~^=+,@.txt",
         "a.b.c..txt")
BIG = 8 << 20


def sync_check(function):
    SYNC_CHECKS.extend(with_each_version(function))
    return function


def change_everything(folder, source):
    """Every kind of change, made in the directory `source`. After each step both sides are the same."""
    top = source / f"from {source.name}"

    def step(name, *changes):
        before = tree(source)
        for task, *arguments in changes:
            task(*arguments)
        assert tree(source) != before, f"the step {name} changes nothing"
        try:
            folder.expect_same_as(source)
        except AssertionError as error:
            raise AssertionError(f"{name} in {source.name}: {error}") from error

    step("create", *[(write, top / "names" / name, f"{name} in {source.name}") for name in NAMES],
         *[(write, top / f"sizes/{size}.bin", os.urandom(size)) for size in SIZES],
         *[(write, top / f"{directory}/Глубже/two words/{number}.txt", f"{directory}{number}")
           for directory in ("move me", "delete me") for number in range(3)],
         ((top / "empty directory").mkdir,), ((top / "delete this empty one").mkdir,))
    step("change", (write, top / "sizes/0.bin", b"not empty now"), (write, top / "sizes/1.bin", b""),
         (write, top / f"sizes/{BLOCK}.bin", os.urandom(BLOCK)),  # the size stays
         (write, top / f"sizes/{BLOCK - 1}.bin", os.urandom(BLOCK + 1)),
         (write, top / f"sizes/{BLOCK + 1}.bin", os.urandom(BLOCK - 1)),
         (append, top / f"sizes/{SIZES[-1]}.bin", b"more"), (write, top / "names" / NAMES[2], "changed"))
    step("rename", (move, top / "names" / NAMES[0], top / "names/Новое имя [1].txt"),
         (move, top / f"sizes/{2 * BLOCK}.bin", top / "empty directory/moved here.bin"),
         (move, top / "move me", top / "Перенесено & moved"),
         (move, top / "Перенесено & moved/Глубже/two words", top / "up here"))
    step("delete", (delete, top / "names" / NAMES[2]), (delete, top / "names" / NAMES[7]),
         (delete, top / "sizes/0.bin"), (delete, top / "delete me"), (delete, top / "delete this empty one"))


def append(path, data):
    with open(path, "ab") as file:
        file.write(data)


def change_both_while_apart(folder, number):
    """New files and one conflict while there is no connection. Returns what `expect_conflict` needs."""
    both = f"both {number}.txt"
    contents = f"{number}: written here".encode(), f"{number}: written there, longer".encode()
    for directory, content in zip((folder.here, folder.there), contents):
        write(directory / both, content)
        write(directory / f"apart {number}/{directory.name}.txt", f"{number} {directory.name}")
    own = tree(folder.here), tree(folder.there)
    folder.scan()
    # The temporary file of a transfer that was cut is not one of the files.
    others = {name: entry for name, entry in (own[0] | own[1]).items() if name != both and "syncthing" not in name}
    return own, (both, contents, others)


@sync_check
def sync_both_ways(test, version):
    """A folder added in the window: every kind of change in both directions, a pause and a conflict."""
    pair = Pair(test, version)
    here, there = test.dir / "picked-here", test.dir / "picked-there"
    here.mkdir()
    pair.open_window(AVOSKA_E2E_PICK_FOLDER=str(here))
    pair.mcp.open_dialog(pair.app, "Add folder", "AddFolder")
    pair.mcp.set_value("Name of the folder", "Общая folder")
    pair.mcp.click("Choose directory…")
    added = wait_for("the new folder", lambda: next(
        (folder for folder in pair.one.get("/rest/config/folders") if folder["label"] == "Общая folder"), None))
    # The window cannot share a folder yet, so this is done in Syncthing. Without the watcher the
    # check decides when Syncthing looks at the files.
    pair.one.request("PATCH", f"/rest/config/folders/{added['id']}", {
        "devices": [*added["devices"], {"deviceID": pair.ids[1]}], "fsWatcherEnabled": False})
    pair.two.add_folder(added["id"], "The same", there, [pair.ids[0]])
    folder = SharedFolder(pair, added["id"], here, there)
    pair.app.wait("dialog", kind="None")
    pair.show(folder)

    change_everything(folder, here)
    change_everything(folder, there)
    pair.mcp.act("Refresh the files")
    pair.row(f"from {there.name}")

    write(here / "both 1.txt", "the same at first")
    folder.expect_same_as(here)
    pair.pause()
    own, conflict = change_both_while_apart(folder, 1)
    assert (tree(here), tree(there)) == own, "something was synced during the pause"
    pair.wait_connected(False)
    pair.resume()
    folder.expect_conflict(*conflict)
    pair.mcp.screenshot(test.output / f"{test.name}-end.png")


@sync_check
def sync_selection_and_modes(test, version):
    """What is unchecked in the window stays as it is on both sides, and the types of folders."""
    pair = Pair(test, version)
    selected = pair.folder("selection")
    here, there = selected.here, selected.there
    # As a pattern the first name would match the second, and the third the fourth.
    for name in ("[ab].txt", "a.txt", "Öl {1,2} !/old.txt", "Öl 1 !/old.txt", "gone.txt", "mine.txt"):
        write(there / name, f"first {name}")
    selected.expect_same_as(there)
    pair.open_window()
    pair.show(selected)
    unchecked = "[ab].txt", "Öl {1,2} !", "gone.txt", "mine.txt"
    pair.toggle(*unchecked)
    pair.apply()
    selected.expect_same_as(there)

    first = tree(here)
    mine = "mine.txt", "Öl {1,2} !/new here.txt"
    for name in mine:
        write(here / name, f"second {name}, made here")
    kept = tree(here)
    for name in ("[ab].txt", "Öl {1,2} !/old.txt", "Öl {1,2} !/new.txt"):
        write(there / name, f"second {name}")
    delete(there / "gone.txt")
    selected.scan()
    # Later than the changes above, so when these have arrived the others had their chance.
    for name in ("a.txt", "Öl 1 !/old.txt"):
        write(there / name, f"second {name}")
    write(here / "sent.txt", "from here")
    sent = {"sent.txt": tree(here)["sent.txt"]}
    now = tree(there) | sent
    selected.scan()
    still_synced = {name: now[name] for name in ("a.txt", "Öl 1 !/old.txt")}
    selected.expect(kept | still_synced | sent, now)

    pair.toggle(*unchecked)
    pair.apply()
    selected.scan()
    now |= {name: kept[name] for name in mine}
    # Changed here while unchecked: a conflict with the content there, which is older and gets the copy.
    copies = {"mine.txt": first["mine.txt"]}
    if version.startswith("v1."):
        # Syncthing 1.x does not say which content its change replaces. The local one is kept as well,
        # and a file that was deleted there comes back.
        selected.expect(now | {"gone.txt": kept["gone.txt"]},
                        copies=copies | {name: kept[name] for name in ("[ab].txt", "Öl {1,2} !/old.txt")})
    else:
        selected.expect(now, copies=copies | {"gone.txt": kept["gone.txt"]})

    send = pair.folder("send", "sendonly")
    write(send.here / "own.txt", "first")
    write(send.here / "both.txt", "first")
    send.expect_same_as(send.here)
    use_in_the_window(pair, send, "own.txt")
    send.expect_same_as(send.here)
    own = tree(send.here)
    write(send.there / "both.txt", "changed there")
    write(send.there / "foreign.txt", "from there")
    send.scan()
    send.expect(own, tree(send.there), needs=(2, 0))
    write(send.here / "own.txt", "second")
    changed = tree(send.there) | {"own.txt": tree(send.here)["own.txt"]}
    send.scan()
    send.expect(tree(send.here), changed, needs=(2, 0))

    receive = pair.folder("receive", "receiveonly")
    write(receive.there / "foreign.txt", "first")
    write(receive.there / "both.txt", "first")
    receive.expect_same_as(receive.there)
    use_in_the_window(pair, receive, "foreign.txt")
    receive.expect_same_as(receive.there)
    foreign = tree(receive.there)
    write(receive.here / "both.txt", "changed here")
    write(receive.here / "own.txt", "from here")
    own = tree(receive.here)
    receive.scan()
    receive.expect(own, foreign)
    write(receive.there / "foreign.txt", "second")
    receive.scan()
    receive.expect(own | {"foreign.txt": tree(receive.there)["foreign.txt"]}, tree(receive.there))
    for folder, kind in ((send, "sendonly"), (receive, "receiveonly")):
        assert pair.one.get(f"/rest/config/folders/{folder.id}")["type"] == kind, "the type has changed"


def use_in_the_window(pair, folder, name):
    """Shows the folder, unchecks the item `name` and checks it again."""
    pair.show(folder)
    for _ in range(2):
        pair.toggle(name)
        pair.apply()


@sync_check
def sync_interrupted(test, version):
    """The network and each of the two Syncthings go away in the middle of a file and come back."""
    pair = Pair(test, version)
    folder = pair.folder("interrupted")
    write(folder.here / "both 1.txt", "the same at first")
    folder.expect_same_as(folder.here)
    pair.open_window()
    pair.show(folder)

    def start_transfer(source, target, name):
        write(source / name, os.urandom(BIG))
        pair.link.hold_after(BIG // 4)
        # Only the source: the other device can be in the middle of the transfer at once, and stays there.
        (pair.one if source == folder.here else pair.two).scan(folder.id)
        seen = []

        def halfway():
            seen[:] = [pair.link.holding, sorted(entry.name for entry in target.iterdir())]
            return pair.link.holding and any(name in entry and entry != name for entry in seen[1])
        wait_for(lambda: f"{name} to be halfway, last seen {seen}", halfway, 60)
        assert name not in tree(target, read=False), "the transfer is over already"

    def restart(syncthing, target, name):
        syncthing.stop()
        pair.link.release()
        assert name not in tree(target, read=False), "the transfer is over already"
        syncthing.start()
        pair.wait_connected()

    start_transfer(folder.there, folder.here, "cut.bin")
    pair.link.cut()
    pair.wait_connected(False)
    own, conflict = change_both_while_apart(folder, 1)
    assert "cut.bin" not in own[0], "the transfer is over already"
    pair.link.restore()
    pair.wait_connected()
    folder.expect_conflict(*conflict)

    start_transfer(folder.there, folder.here, "download.bin")
    mark = pair.app.mark()
    restart(pair.one, folder.here, "download.bin")
    pair.app.wait("ready", mark, seconds=60)
    folder.expect_same_as(folder.there)
    pair.mcp.act("Refresh the files")
    pair.row("download.bin")

    start_transfer(folder.here, folder.there, "upload.bin")
    restart(pair.two, folder.there, "upload.bin")
    folder.expect_same_as(folder.here)
    # The window still controls the Syncthing that was restarted.
    pair.pause()
    pair.resume()


def look_at_everything(pair):
    """Opens every dialog about a folder or a device, and the others."""
    app, mcp = pair.app, pair.mcp
    config = pair.one.get("/rest/config")
    for folder in config["folders"]:
        mcp.open_files(app, folder["label"])
        mcp.close_dialog(app)
    mcp.click("Devices")
    for device in config["devices"]:
        own = device["deviceID"] == pair.ids[0]
        mcp.open_dialog(app, device["name"], "OwnDevice" if own else "Device")
        if not own:
            mcp.open_dialog(app, "Remove device", "RemoveDevice")
            mcp.open_dialog(app, "Cancel", "Device")
            mcp.open_dialog(app, "Name and owner", "EditDevice")
        mcp.close_dialog(app)
    mcp.click("Folders")
    for label, kind in (("Add folder", "AddFolder"), ("Settings", "Settings"), ("Inbox", "Inbox")):
        mcp.open_dialog(app, label, kind)
        mcp.close_dialog(app)
    for label, kind in (("Connect device", "ConnectNear"), ("Enter ID", "ConnectCode"), ("My ID", "ConnectMine")):
        mcp.open_dialog(app, label, kind)
    mcp.close_dialog(app)


@sync_check
def table_shows_every_state(test, version):
    """Rows, columns and cells for folders and devices in every state, and what the other device does."""
    pair = Pair(test, version)
    shared = pair.folder("shared")
    write(shared.here / "some.txt", "text")
    shared.expect_same_as(shared.here)
    pair.seed_configuration(shared)
    broken = pair.folder("broken")
    broken.scan()
    delete(broken.here / ".stfolder")
    pair.one.scan("broken", has_error=True)
    pair.one.add_folder("asked", "Asked", test.dir / "asked-here", [pair.ids[1]])
    pair.one.add_folder("alone", "Alone", test.dir / "alone")
    pair.two.add_folder("offered", "Offered", test.dir / "offered-there", [pair.ids[0]])
    pair.one.add_folder("offered", "Offered", test.dir / "offered-here")
    pair.open_window()
    app, mcp = pair.app, pair.mcp

    def row(label, description):
        mcp.expect(label, description=description)

    def cell(folder, device, description, checked=True):
        properties = mcp.expect(f"{folder}, {device}", description=description, checked=checked)
        assert properties["accessibleReadOnly"], properties

    for device, state in (("Laptop", "Online"), ("Старый NAS", "Not connected yet"),
                          ("Vault", "Not connected yet"), ("Phone", "Paused")):
        row(device, state)
    row("Folder shared", "Up to date, 4 B · 1 file")
    cell("Folder shared", "Laptop", "Up to date")
    cell("Folder shared", "Phone", "Not shared", False)
    row("Archive", "Paused")
    cell("Archive", "Старый NAS", "Shared, offline")
    cell("Archive", "Tablet", "Shared, offline, added by Старый NAS")
    cell("Archive", "Vault", "Shared, offline, encrypted there")
    row("Folder broken", "Problem: folder marker missing (this indicates potential data loss, search docs/forum to "
        "get information about how to proceed), 0 B · 0 files")
    row("Alone", "Only here, 0 B · 0 files")
    cell("Alone", "Laptop", "Not shared", False)
    cell("Offered", "Laptop", "Offered by this device", False)
    row("Asked", "Waiting for an answer, 0 B · 0 files")
    cell("Asked", "Laptop", "Waiting for an answer")
    mcp.find("Problem with Folder broken")
    mcp.screenshot(test.output / f"{test.name}-states.png")

    # From here on nothing is done in the window.
    done = app.mark()
    write(test.dir / "asked-there/theirs.txt", "text")
    pair.two.add_folder("asked", "Asked", test.dir / "asked-there", [pair.ids[0]])
    cell("Asked", "Laptop", "Up to date")
    row("Asked", "Up to date, 4 B · 1 file")
    pair.two.stop()
    row("Laptop", "Offline")
    cell("Asked", "Laptop", "Shared, offline")
    cell("Folder shared", "Laptop", "Shared, offline")
    mcp.screenshot(test.output / f"{test.name}-offline.png")
    assert not {"dialog", "cursor", "selected"} & {event["event"] for event in app.events()[done:]}


@sync_check
def existing_configuration_is_kept(test, version):
    """What was set in Syncthing before is the same after everything that the window can do."""
    pair = Pair(test, version)
    shared = pair.folder("shared")
    write(shared.here / "some.txt", "text")
    write(shared.here / "other.txt", "text")
    shared.expect_same_as(shared.here)
    patterns = ["// my patterns", "", "(?d)*.bak", "!keep me"]
    pair.one.request("POST", "/rest/db/ignores", {"ignore": patterns}, folder=shared.id)
    before = pair.seed_configuration(shared)

    def unchanged(action, added=()):
        places = pair.configuration_changes(before, added)
        assert not places, f"{action} has changed {places}"

    picked = test.dir / "picked"
    picked.mkdir()
    pair.open_window(AVOSKA_E2E_PICK_FOLDER=str(picked))
    look_at_everything(pair)
    unchanged("Looking at everything")
    pair.show(shared)
    for _ in range(2):  # uncheck, check again
        pair.toggle("some.txt")
        pair.apply()
        lines = pair.one.get("/rest/db/ignores", folder=shared.id)["ignore"]
        assert lines[:len(patterns)] == patterns, lines
    assert lines == patterns, lines
    unchanged("Applying a selection")
    # The phone was paused before, and it stays so.
    pair.pause()
    pair.app.stop()
    pair.open_window(AVOSKA_E2E_PICK_FOLDER=str(picked))
    pair.resume()
    unchanged("Pausing, starting the application again and resuming")
    pair.mcp.open_dialog(pair.app, "Add folder", "AddFolder")
    pair.mcp.click("Choose directory…")
    added = wait_for("the new folder", lambda: [folder for folder in pair.one.get("/rest/config/folders")
                                                if Path(folder["path"]) == picked])
    unchanged("Adding a folder", [folder["id"] for folder in added])
    assert pair.DEFAULTS.items() <= added[0].items(), "the defaults for new folders were not used"
    shared.expect_same_as(shared.here)
