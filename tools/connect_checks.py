"""Checks of connecting, declining and removing a device in the window. The other device is an unmodified
Syncthing, which gets the version of the check and is only used over its REST API.

Discovery is off, so the list of devices nearby is always empty here."""
import json
import time

from rest_checks import last_dial
from sync_pair import Pair, tree, with_each_version, write
from syncthing_fixture import wait_for

CONNECT_CHECKS = []
OWNER = "Аня Tester"
OWNER_FIELD = "Owner, stored only on this computer"


def connect_check(function):
    CONNECT_CHECKS.extend(with_each_version(function))
    return function


def open_code_page(pair):
    pair.mcp.close_dialog(pair.app)
    pair.mcp.open_dialog(pair.app, "Connect device", "ConnectNear")
    pair.mcp.open_dialog(pair.app, "Enter ID", "ConnectCode")


def enter(pair, text):
    """Enters an ID. Returns where the news about it begin."""
    pair.mcp.set_value("Device ID", text)
    mark = pair.app.mark()
    pair.mcp.click("Continue")
    return mark


def answer(pair, button, action):
    """Presses a button of a dialog about a device and waits until Syncthing has done it."""
    mark = pair.app.mark()
    pair.mcp.click(button)
    pair.app.wait("device", mark, action=action, ok=True)


def pending(syncthing, device):
    return syncthing.get("/rest/cluster/pending/devices").get(device)


def assert_owner_is_private(pair):
    config = json.dumps(pair.one.get("/rest/config"), ensure_ascii=False)
    assert OWNER not in config and OWNER not in (pair.one.home / "config.xml").read_text(encoding="utf-8")


@connect_check
def connect_by_code(test, version):
    """A device is added by its ID, waits for the other side, also over restarts, and connects."""
    pair = Pair(test, version, connected=False)
    before = pair.seed_configuration()
    mine, other = pair.ids
    known = next(device["deviceID"] for device in before["devices"] if device["name"] == "Vault")
    pair.open_window()
    app, mcp = pair.app, pair.mcp
    assert not app.events("asks-nearby"), "the local network was asked before it was shown"
    mcp.open_dialog(app, "Connect device", "ConnectNear")
    app.wait("nearby", devices=0)
    mcp.find("No new devices were found in the local network. Syncthing has to run on the other device. "
             "You can also enter its ID.")
    mcp.screenshot(test.output / f"{test.name}-nearby.png")
    mcp.open_dialog(app, "Enter ID", "ConnectCode")
    asked = len(app.events("asks-nearby"))
    assert asked, "the local network was not asked"
    # The last character is a checksum of those before.
    typo = other[:-1] + ("A" if other[-1] != "A" else "B")
    for text, problem, message in (
            ("ABCDEFG-1234567", "NotADeviceId", "This is not a device ID. It has 8 groups of 7 Latin letters and digits."),
            (typo, "NotADeviceId", "This is not a device ID. It has 8 groups of 7 Latin letters and digits."),
            (f" {mine.lower()} ", "OwnDeviceId", "This is the ID of this computer. Enter the one of the other device."),
            (known.replace("-", " "), "DeviceKnown", "This device is in the list already.")):
        mark = enter(pair, text)
        app.wait("id", mark, problem=problem)
        mcp.find(message)
    assert not pair.configuration_changes(before), "a wrong ID has changed something"

    mark = enter(pair, other.lower().replace("-", " "))
    app.wait("dialog", mark, kind="Verify")
    mcp.expect("Device ID", value=other)
    mcp.set_value(OWNER_FIELD, OWNER)
    mcp.screenshot(test.output / f"{test.name}-verify.png")
    mark = app.mark()
    answer(pair, "The IDs match", "add")
    app.wait("dialog", mark, kind="Device")
    mcp.screenshot(test.output / f"{test.name}-waiting.png")
    assert pair.configuration_changes(before) == [f"/devices/{other}"]
    assert_owner_is_private(pair)
    request = wait_for("the request on the other device", lambda: pending(pair.two, mine), 90)
    assert request["name"] == pair.one.get(f"/rest/config/devices/{mine}")["name"], request

    mcp.close_dialog(app)
    mcp.click("Devices")
    waiting = {"description": f"{OWNER}, Not connected yet, Has to accept the request, 0 folders"}
    mcp.expect(other[:7], **waiting)
    mark = app.mark()
    pair.one.stop()
    app.wait("dropped", mark)
    pair.one.start()
    app.wait("ready", mark, seconds=60)
    mcp.expect(other[:7], **waiting)
    # The device refuses every attempt, which Syncthing reports as a short connection.
    for _ in range(2):
        dialled = last_dial(pair.one)
        wait_for("another attempt", lambda: last_dial(pair.one) != dialled, 90)
        for _ in range(8):
            assert mcp.properties(other[:7])["accessibleDescription"] == waiting["description"]
            time.sleep(0.2)
    assert len(app.events("asks-nearby")) == asked, "the local network is asked although it is not shown"

    # The other side accepts. Then the device gets the name that it has given itself.
    pair.two.request("POST", "/rest/config/devices", {"deviceID": mine, "name": "Desktop", "addresses": ["dynamic"]})
    pair.wait_connected()
    online = {"description": f"{OWNER}, Online, No shared folders, 0 folders"}
    name = pair.two.get(f"/rest/config/devices/{other}")["name"]
    mcp.expect(name, **online)
    assert pair.configuration_changes(before) == [f"/devices/{other}"]
    app.stop()
    pair.open_window()
    pair.mcp.click("Devices")
    pair.mcp.expect(name, **online)
    assert_owner_is_private(pair)


@connect_check
def answer_a_request(test, version):
    """A request comes back after Decline, but not after "Decline permanently"; the ID ends that too."""
    pair = Pair(test, version, connected=False)
    before = pair.seed_configuration()
    mine, other = pair.ids
    # A name that would turn the text after it around.
    pair.two.request("PATCH", f"/rest/config/devices/{other}", {"name": "Lap\u202etop\n2"})
    pair.one.events("PendingDevicesChanged")
    pair.open_window()
    app, mcp = pair.app, pair.mcp
    mcp.expect("Inbox", description="No requests")
    pair.two.request("POST", "/rest/config/devices", {
        "deviceID": mine, "name": "Desktop", "addresses": [f"tcp://127.0.0.1:{pair.one.listen_port}"]})

    def open_request():
        wait_for("the request", lambda: pending(pair.one, other), 90)
        mcp.expect("Inbox", description="1 request")
        mcp.close_dialog(app)
        mcp.open_dialog(app, "Inbox", "Inbox")
        label = next(label for label in ("Laptop 2", "Laptop2", "Lap top 2") if mcp.find_all(label))
        mcp.open_dialog(app, label, "Request")
        mcp.expect("Device ID", value=other)
        mcp.expect("Decline permanently", checked=False)

    def notified():
        if test.desktop.kind not in ("x11", "wayland"):
            return len(app.events("asked"))
        return test.desktop.notifications.read_text(encoding="utf-8").count("A device wants to connect")

    open_request()
    mcp.screenshot(test.output / f"{test.name}-request.png")
    wait_for("the notification", lambda: notified() == 1)
    answer(pair, "Decline", "dismiss")
    assert not pair.configuration_changes(before)
    open_request()
    asked = [entry["deviceID"] for event in pair.one.events("PendingDevicesChanged")
             for entry in event["data"].get("added") or ()]
    assert asked.count(other) >= 2, f"the request was not dismissed: {asked}"

    mcp.act("Decline permanently")
    mcp.expect("Decline permanently", checked=True)
    answer(pair, "Decline", "ignore")
    assert pair.configuration_changes(before) == ["/remoteIgnoredDevices"]
    *old, ignored = pair.one.get("/rest/config")["remoteIgnoredDevices"]
    assert old == before["remoteIgnoredDevices"] and ignored["deviceID"] == other, "another device is ignored"
    for _ in range(2):  # the first attempt can have begun before
        dialled = last_dial(pair.two)
        wait_for("another attempt of the other device", lambda: last_dial(pair.two) != dialled, 90)
        assert not pending(pair.one, other), "a declined device asks again"
    mcp.expect("Inbox", description="No requests")
    assert notified() == 1, "the same request was reported again"
    mcp.open_dialog(app, "Inbox", "Inbox")
    mcp.find("Declined")
    mcp.screenshot(test.output / f"{test.name}-declined.png")

    open_code_page(pair)
    mark = enter(pair, other)
    app.wait("dialog", mark, kind="Verify")
    answer(pair, "The IDs match", "add")
    pair.wait_connected()
    assert pair.configuration_changes(before) == [f"/devices/{other}"], "the device is still ignored"


@connect_check
def remove_a_device(test, version):
    """Removing ends the sharing and keeps the files. The device can ask again and is accepted."""
    pair = Pair(test, version)
    shared = pair.folder("shared")
    write(shared.here / "some.txt", "text")
    shared.expect_same_as(shared.here)
    before = pair.seed_configuration(shared)
    files = tree(shared.here)
    mine, other = pair.ids
    pair.open_window()
    app, mcp = pair.app, pair.mcp
    mcp.click("Devices")
    mcp.open_dialog(app, "Laptop", "Device")
    # A device that was set up in Syncthing gets a name and an owner here.
    mcp.open_dialog(app, "Name and owner", "EditDevice")
    mcp.set_value(OWNER_FIELD, OWNER)
    answer(pair, "Save", "edit")
    mcp.close_dialog(app)
    mcp.expect("Laptop", description=f"{OWNER}, Online, 1 folder")
    assert not pair.configuration_changes(before), "the owner has changed something in Syncthing"
    mcp.open_dialog(app, "Laptop", "Device")
    mcp.open_dialog(app, "Name and owner", "EditDevice")
    mcp.set_value("Name on this computer", "Renamed")
    answer(pair, "Save", "edit")
    assert pair.configuration_changes(before) == [f"/devices/{other}/name"]
    assert_owner_is_private(pair)
    pair.one.request("PATCH", f"/rest/config/devices/{other}", {"name": "Laptop"})
    mcp.find("Laptop")
    mcp.open_dialog(app, "Remove device", "RemoveDevice")
    mcp.open_dialog(app, "Cancel", "Device")
    assert not pair.configuration_changes(before), "a question has changed something"
    mcp.open_dialog(app, "Remove device", "RemoveDevice")
    mcp.screenshot(test.output / f"{test.name}-question.png")
    answer(pair, "Remove", "remove")
    ended = [f"/devices/{other}", f"/folders/shared/devices/{other}"]
    assert pair.configuration_changes(before) == ended
    assert tree(shared.here) == files and tree(shared.there) == files, "files are gone"
    wait_for("the window without the device", lambda: not mcp.find_all("Laptop"))

    # The other device still has this one and tries to connect.
    pair.two.request("PATCH", f"/rest/config/devices/{other}", {"name": "Its own name"})
    pair.two.request("PATCH", f"/rest/config/devices/{mine}", {
        "addresses": [f"tcp://127.0.0.1:{pair.one.listen_port}"]})
    asked = wait_for("the request", lambda: pending(pair.one, other), 90)
    assert asked["name"] == "Its own name", asked
    mcp.expect("Inbox", description="1 request")
    mcp.open_dialog(app, "Inbox", "Inbox")
    mcp.open_dialog(app, asked["name"], "Request")
    mcp.set_value("Name on this computer", "Back again")
    mcp.set_value(OWNER_FIELD, OWNER)
    answer(pair, "Accept", "add")
    pair.wait_connected()
    mcp.expect("Back again", description=f"{OWNER}, Online, No shared folders, 0 folders")
    assert pair.one.get(f"/rest/config/devices/{other}")["name"] == "Back again"
    places = pair.configuration_changes(before)
    assert all(place.startswith(f"/devices/{other}/") or place == ended[1] for place in places), places
    assert_owner_is_private(pair)
