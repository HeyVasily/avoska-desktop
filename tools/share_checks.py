"""Checks of sharing folders in the window. The other device is an unmodified Syncthing, which gets the
version of the check and is only used over its REST API."""
import time

from sync_checks import change_everything, start_transfer
from sync_pair import Pair, SharedFolder, tree, with_each_version, write
from syncthing_fixture import wait_for

SHARE_CHECKS = []
MODES = {"sendreceive": "Send and receive", "sendonly": "Send only", "receiveonly": "Receive only"}
FOREVER = "Decline permanently"
NO_OFFERS = "Do not show further offers of this folder"
OFFERS = "/rest/cluster/pending/folders"


def share_check(function):
    SHARE_CHECKS.extend(with_each_version(function))
    return function


def done(pair, action, press, *arguments, event="folder"):
    """Does something in the window and waits until Syncthing has done it."""
    mark = pair.app.mark()
    press(*arguments)
    pair.app.wait(event, mark, action=action, ok=True)


def toggle(pair, folder, action="share"):
    done(pair, action, pair.mcp.act, f"{folder}, Laptop")


def end(pair, folder, action, kind, button, **boxes):
    """Ends a share through the cell, which asks first."""
    pair.mcp.open_dialog(pair.app, f"{folder}, Laptop", kind)
    for box, checked in boxes.items():
        pair.mcp.expect(box, checked=False)
        if checked:
            pair.mcp.act(box)
            pair.mcp.expect(box, checked=True)
    done(pair, action, pair.mcp.click, button)


def offered(syncthing, folder, device):
    return syncthing.get(OFFERS).get(folder, {}).get("offeredBy", {}).get(device)


def expect_cell(pair, folder, description, checked=True):
    pair.mcp.expect(f"{folder}, Laptop", description=description, checked=checked)


def expect_union(folder, *trees):
    """Both devices have everything of the `trees`, which have no path in common."""
    folder.scan()
    folder.expect({name: entry for one in trees for name, entry in one.items()})


def announced(pair):
    """A new connection, on which `one` has heard what the other device shares."""
    def heard():
        return [event["id"] for event in pair.one.events("ClusterConfigReceived")
                if event["data"]["device"] == pair.ids[1]]
    before = heard()
    pair.reconnect()
    wait_for("the folders of the other device", lambda: heard() != before, 30)


def open_offer(pair, name):
    pair.mcp.close_dialog(pair.app)
    pair.mcp.open_dialog(pair.app, "Inbox", "Inbox")
    # The table below can have a folder with this name.
    mark = pair.app.mark()
    pair.mcp.call("invoke_accessibility_action", elementHandle=wait_for(
        f"the offer {name}", lambda: pair.mcp.find_all(name), 10)[-1], action="Default_")
    pair.app.wait("dialog", mark, kind="Offer")


def accept(pair, place, mode="sendreceive", has_files=False):
    pair.mcp.set_value("Where to save it", str(place))
    if mode != "sendreceive":
        pair.mcp.act("Mode on this computer")
        pair.mcp.act(MODES[mode])
        pair.mcp.expect("Mode on this computer", value=MODES[mode])
    if has_files:
        before = pair.one.get("/rest/config")
        pair.mcp.open_dialog(pair.app, "Accept folder", "UseDirectory")
        assert not pair.configuration_changes(before), "the question has changed something"
    done(pair, "new", pair.mcp.click, "Use this directory" if has_files else "Accept folder", event="offer")
    pair.app.wait("dialog", kind="Folder")
    pair.mcp.close_dialog(pair.app)


@share_check
def share_a_folder(test, version):
    """Add, offer, revoke, offer again, sync, stop for good and share once more, all in the table."""
    pair = Pair(test, version)
    before = pair.seed_configuration()
    mine, other = pair.ids
    here, there = test.dir / "docs-here", test.dir / "docs-there"
    write(here / "was here.txt", "before the folder")
    pair.open_window()
    app, mcp = pair.app, pair.mcp
    added = pair.add_in_the_window(here, "Docs", has_files=True)
    unchanged = {"added_folders": [added["id"]]}
    assert pair.DEFAULTS.items() <= added.items() and not pair.configuration_changes(before, **unchanged)
    assert [share["deviceID"] for share in added["devices"]] == [mine], added["devices"]

    expect_cell(pair, "Docs", "Not shared", False)
    toggle(pair, "Docs")
    expect_cell(pair, "Docs", "Waiting for an answer")
    mcp.screenshot(test.output / f"{test.name}-waiting.png")
    assert wait_for("the offer", lambda: offered(pair.two, added["id"], mine))["label"] == "Docs"
    end(pair, "Docs", "revoke", "RevokeOffer", "Revoke")
    expect_cell(pair, "Docs", "Not shared", False)
    wait_for("the end of the offer", lambda: not offered(pair.two, added["id"], mine))
    toggle(pair, "Docs")
    wait_for("the second offer", lambda: offered(pair.two, added["id"], mine))
    pair.two.add_folder(added["id"], "Their name", there, [mine])
    folder = SharedFolder(pair, added["id"], here, there)
    folder.expect_same_as(here)
    expect_cell(pair, "Docs", "Up to date")
    # The check decides when Syncthing looks at the files.
    pair.one.request("PATCH", f"/rest/config/folders/{added['id']}", {"fsWatcherEnabled": False})
    change_everything(folder, here)
    change_everything(folder, there)

    files = tree(here)
    end(pair, "Docs", "stop", "StopShare", "Stop sharing", **{NO_OFFERS: True})
    expect_cell(pair, "Docs", "Not shared", False)
    refused = pair.one.get(f"/rest/config/devices/{other}")["ignoredFolders"]
    assert [folder["id"] for folder in refused] == [added["id"]], refused
    write(there / "later.txt", "after the end")
    folder.scan()
    announced(pair)
    wait_for("the other device to know", lambda: pair.two.get(
        "/rest/db/completion", folder=added["id"], device=mine)["remoteState"] == "notSharing")
    assert not offered(pair.one, added["id"], other), "the offer has come back"
    assert tree(here) == files and tree(there).items() >= files.items()
    mcp.expect("Inbox", description="No requests")

    # The declined offer could be an encrypted one, so its dialog comes first.
    mcp.open_dialog(app, "Docs, Laptop", "Offer")
    done(pair, "existing", mcp.click, "Accept folder", event="offer")
    app.wait("dialog", kind="Folder")
    mcp.close_dialog(app)
    folder.expect_same_as(there)
    expect_cell(pair, "Docs", "Up to date")
    changes = pair.configuration_changes(before, **unchanged)
    assert not changes, f"something else has changed: {changes}"


@share_check
def accept_a_folder(test, version):
    """Offers are accepted in every mode, declined, and accepted after all."""
    pair = Pair(test, version)
    mine, other = pair.ids
    pair.open_window()
    app, mcp = pair.app, pair.mcp

    def offer(name):
        folder = SharedFolder(pair, name.lower().replace(" ", "-"), test.dir / f"{name}-here", test.dir / f"{name}-there")
        write(folder.there / f"from there {name}.txt", name)
        pair.two.add_folder(folder.id, name, folder.there, [mine])
        wait_for("the offer", lambda: offered(pair.one, folder.id, other))
        mcp.expect("Inbox", description="1 request")
        return folder

    for mode in MODES:
        folder = offer(f"Mode {mode}")
        open_offer(pair, f"Mode {mode}")
        proposed = mcp.properties("Where to save it")["accessibleValue"]
        assert proposed.endswith(f"Mode {mode}"), proposed
        if mode == "sendreceive":
            mcp.screenshot(test.output / f"{test.name}-offer.png")
        accept(pair, folder.here, mode)
        config = pair.one.get(f"/rest/config/folders/{folder.id}")
        assert (config["type"], config["label"]) == (mode, f"Mode {mode}"), config
        assert [share["deviceID"] for share in config["devices"]] in ([mine, other], [other, mine]), config
        theirs = tree(folder.there)
        pair.one.wait_idle(folder.id)
        write(folder.here / "from here.txt", "text")
        own = {"from here.txt": tree(folder.here)["from here.txt"]}
        folder.scan()
        if mode == "sendreceive":
            folder.expect(theirs | own)
        elif mode == "sendonly":
            folder.expect(own, theirs | own, needs=(1, 0))
        else:
            folder.expect(theirs | own, theirs)
        # The mode can be another one later.
        mcp.open_dialog(app, f"Mode {mode}", "Folder")
        mcp.expect("Mode on this computer", value=MODES[mode])
        new = "receiveonly" if mode == "sendreceive" else "sendreceive"
        mcp.act("Mode on this computer")
        done(pair, new, mcp.act, MODES[new])
        assert pair.one.get(f"/rest/config/folders/{folder.id}")["type"] == new
        mcp.close_dialog(app)
        if mode == "sendonly":
            expect_union(folder, theirs, own)

    folder = offer("Union")
    write(folder.here / "own.txt", "was here before")
    trees = tree(folder.here), tree(folder.there)
    open_offer(pair, "Union")
    accept(pair, folder.here, has_files=True)
    expect_union(folder, *trees)

    folder = offer("Theirs")
    write(folder.here / "own.txt", "was here before")
    trees = tree(folder.here), tree(folder.there)
    pair.one.add_folder(folder.id, "Own name", folder.here)
    expect_cell(pair, "Own name", "Offered by this device", False)
    before = pair.one.get("/rest/config")
    open_offer(pair, "Theirs")
    mcp.screenshot(test.output / f"{test.name}-is-here.png")
    done(pair, "existing", mcp.click, "Accept folder", event="offer")
    assert pair.configuration_changes(before) == [f"/folders/{folder.id}/devices/{other}"]
    mcp.close_dialog(app)
    expect_union(folder, *trees)
    expect_cell(pair, "Own name", "Up to date")

    before = pair.one.get("/rest/config")
    folder = offer("Refused")
    open_offer(pair, "Refused")
    done(pair, "dismiss", mcp.click, "Decline", event="offer")
    assert not offered(pair.one, folder.id, other)
    announced(pair)
    assert offered(pair.one, folder.id, other), "a dismissed offer is gone for good"
    assert not pair.configuration_changes(before)
    mcp.expect("Inbox", description="1 request")
    open_offer(pair, "Refused")
    mcp.expect(FOREVER, checked=False)
    mcp.act(FOREVER)
    mcp.expect(FOREVER, checked=True)
    done(pair, "ignore", mcp.click, "Decline", event="offer")
    assert pair.configuration_changes(before) == [f"/devices/{other}/ignoredFolders"]
    announced(pair)
    assert not offered(pair.one, folder.id, other), "a declined folder is offered again"
    mcp.expect("Inbox", description="No requests")
    open_offer(pair, "Refused")
    assert not mcp.find_all("Decline")
    accept(pair, folder.here)
    folder.expect_same_as(folder.there)
    assert pair.configuration_changes(before, [folder.id]) == [], "the folder is still declined"


@share_check
def share_beside_others(test, version):
    """Shares with a password or from an introducer, and what else is set, stay through every change."""
    pair = Pair(test, version)
    shared = pair.folder("shared")
    write(shared.here / "some.txt", "text")
    shared.expect_same_as(shared.here)
    before = pair.seed_configuration(shared)
    other = pair.ids[1]
    pair.open_window()
    app, mcp = pair.app, pair.mcp

    def changed(*places):
        found = pair.configuration_changes(before)
        assert found == list(places), found

    mcp.act("Folder shared, Vault")
    mcp.find("This device is set as untrusted, so it gets folders only with a password. Share them in Syncthing.")
    changed()
    mcp.click("Dismiss")
    share = f"/folders/archive/devices/{other}"
    toggle(pair, "Archive")
    changed(share)
    mcp.open_dialog(app, "Archive", "Folder")
    mcp.act("Mode on this computer")
    done(pair, "receiveonly", mcp.act, "Receive only")
    changed(share, "/folders/archive/type")
    mcp.act("Mode on this computer")
    done(pair, "sendonly", mcp.act, "Send only")
    changed(share)
    mcp.open_dialog(app, "Resume", "ResumeFolder")
    changed(share)
    done(pair, "resume", mcp.click, "Resume")
    changed(share, "/folders/archive/paused")
    mcp.close_dialog(app)
    # Resumed, the application learns that nobody has accepted it.
    expect_cell(pair, "Archive", "Waiting for an answer")
    end(pair, "Archive", "revoke", "RevokeOffer", "Revoke")
    changed("/folders/archive/paused")
    end(pair, "Folder shared", "stop", "StopShare", "Stop sharing", **{NO_OFFERS: False})
    changed("/folders/archive/paused", f"/folders/shared/devices/{other}")
    toggle(pair, "Folder shared")
    changed("/folders/archive/paused")
    shared.expect_same_as(shared.here)
    expect_cell(pair, "Folder shared", "Up to date")

    files = tree(shared.here)
    mcp.open_dialog(app, "Folder shared", "Folder")
    mcp.open_dialog(app, "Remove from this computer", "RemoveFolder")
    mcp.screenshot(test.output / f"{test.name}-remove.png")
    done(pair, "remove", mcp.click, "Remove from this computer")
    assert "shared" not in [folder["id"] for folder in pair.one.get("/rest/config/folders")]
    assert tree(shared.here) == files and tree(shared.there) == files, "files are gone"
    wait_for("the window without the folder", lambda: not mcp.find_all("Folder shared"))
    announced(pair)
    mcp.expect("Inbox", description="1 request")
    open_offer(pair, "Folder shared")
    accept(pair, shared.here, has_files=True)
    # Syncthing may refuse the directory; then the window says so.
    status = wait_for("a scan or an error", lambda: (it := pair.one.status("shared"))["state"] in ("idle", "error")
                      and (it["error"] or pair.one.was_scanned("shared")) and it, 60)
    test.result["after_removing"] = status["error"]
    if status["error"]:
        wait_for("the error in the window", lambda: status["error"] in mcp.properties(
            "Folder shared")["accessibleDescription"])
    else:
        write(shared.there / "new.txt", "after all")
        shared.expect_same_as(shared.there)


@share_check
def share_through_failures(test, version):
    """An offer to a device that is away, and what the table says while things go wrong."""
    pair = Pair(test, version)
    here, there = test.dir / "late-here", test.dir / "late-there"
    write(here / "first.txt", "text")
    pair.one.add_folder("late", "Late", here)
    pair.one.wait_idle("late")
    pair.open_window()
    app, mcp = pair.app, pair.mcp
    mcp.expect("Laptop", description="Online")
    time.sleep(4)  # the application takes a connection of less than three seconds for a refused one
    pair.two.stop()
    mcp.expect("Laptop", description="Offline")
    toggle(pair, "Late")
    expect_cell(pair, "Late", "Will be offered when both are online")
    pair.two.start()
    wait_for("the offer", lambda: offered(pair.two, "late", pair.ids[0]), 60)
    expect_cell(pair, "Late", "Waiting for an answer")
    pair.two.add_folder("late", "Late", there, [pair.ids[0]])
    folder = SharedFolder(pair, "late", here, there)
    folder.expect_same_as(here)
    expect_cell(pair, "Late", "Up to date")

    pair.pause()
    expect_cell(pair, "Late", "Shared, device paused")
    pair.resume()
    expect_cell(pair, "Late", "Up to date")

    start_transfer(pair, folder, here, there, "peer stops.bin")
    pair.two.stop()
    pair.link.release()
    expect_cell(pair, "Late", "Shared, offline")
    assert "peer stops.bin" not in tree(there, read=False), "the transfer is over already"
    pair.two.start()
    pair.wait_connected()
    folder.expect_same_as(here)
    expect_cell(pair, "Late", "Up to date")

    start_transfer(pair, folder, there, here, "own stops.bin")
    mark = app.mark()
    pair.one.stop()
    pair.link.release()
    app.wait("dropped", mark)
    pair.one.start()
    app.wait("ready", mark, seconds=60)
    pair.wait_connected()
    folder.expect_same_as(there)
    expect_cell(pair, "Late", "Up to date")
