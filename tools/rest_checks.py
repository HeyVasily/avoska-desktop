"""Checks without a window: how Syncthing behaves where the application relies on it.

`one` is the Syncthing of the application, `two` the one on the other device. Where the versions
differ, the check says so."""
import re

from sync_pair import Pair, tree, with_each_version, write
from syncthing_fixture import new_device_id, wait_for

REST_CHECKS = []


def rest_check(function):
    REST_CHECKS.extend(with_each_version(function))
    return function


def device_path(pair):
    """Where `one` keeps the settings of `two`."""
    return f"/rest/config/devices/{pair.ids[1]}"


@rest_check
def patching_the_devices_of_a_folder(test, version):
    """Complete entries keep the password and the introducer. An entry that has only an identifier
    takes both over from the entry that was at its place in the list, whichever device that was."""
    pair = Pair(test, version)
    nas, vault, guest = (new_device_id(test.dir / name) for name in ("nas", "vault", "guest"))
    for syncthing in (pair.one, pair.two):
        own = syncthing.id()
        for device in (nas, vault, guest):
            syncthing.request("POST", "/rest/config/devices", {"deviceID": device, "name": "a device"})
        syncthing.add_folder("shared", "Shared", test.dir / f"shared-{syncthing.port}")
        folder = "/rest/config/folders/shared"

        def patch(entries):
            syncthing.request("PATCH", folder, {"devices": entries})
            return {entry["deviceID"]: (entry["introducedBy"], entry["encryptionPassword"])
                    for entry in syncthing.get(folder)["devices"]}
        secret, nothing = (nas, "a secret"), ("", "")
        shares = patch([{"deviceID": own}, {"deviceID": nas}, {
            "deviceID": vault, "introducedBy": nas, "encryptionPassword": "a secret"}])
        assert shares[vault] == secret
        complete = syncthing.get(folder)["devices"]
        expected = {own: nothing, nas: nothing, vault: secret}
        shares = patch([*complete, {"deviceID": guest}])
        assert shares == expected | {guest: nothing}
        shares = patch(complete)
        assert shares == expected
        syncthing.request("PATCH", folder, {"label": "Another label"})
        assert syncthing.get(folder)["devices"] == complete

        # Another device at the place of the vault gets its password.
        order = [entry["deviceID"] for entry in complete]
        replaced = [guest if device == vault else device for device in order]
        shares = patch([{"deviceID": device} for device in replaced])
        assert shares == {own: nothing, nas: nothing, guest: secret}
        patch(complete)
        moved = [vault, *(device for device in order if device != vault)]
        inherited = [(entry["introducedBy"], entry["encryptionPassword"]) for entry in complete]
        shares = patch([{"deviceID": device} for device in moved])
        assert shares == dict(zip(moved, inherited))


@rest_check
def pending_requests(test, version):
    """Offers of folders and requests of devices: dismissed ones come back, ignored ones do not."""
    pair = Pair(test, version)
    one, two, other = pair.one, pair.two, pair.ids[1]
    one.events("PendingDevicesChanged")
    one.events("PendingFoldersChanged")

    def offers():
        return {folder for folder, entry in one.get("/rest/cluster/pending/folders").items()
                if other in entry["offeredBy"]}

    def wait_offers(*expected):
        seen = []

        def reached():
            seen[:] = [offers()]
            return seen[0] == set(expected)
        wait_for(lambda: f"the offers {expected}, last seen {seen}", reached)

    # An offer is also pending when a folder with the identifier exists here.
    one.add_folder("exists", "Here", test.dir / "exists-here")
    for folder in ("exists", "offer"):
        two.add_folder(folder, f"Label of {folder}", test.dir / f"{folder}-there", [pair.ids[0]])
    wait_offers("exists", "offer")
    offered = one.get("/rest/cluster/pending/folders")["offer"]["offeredBy"][other]
    assert offered["label"] == "Label of offer", offered
    assert (offered["receiveEncrypted"], offered["remoteEncrypted"]) == (False, False), offered
    one.request("DELETE", "/rest/cluster/pending/folders", folder="offer", device=other)
    assert offers() == {"exists"}
    pair.reconnect()
    wait_offers("exists", "offer")

    one.request("PATCH", device_path(pair), {"ignoredFolders": [
        {"id": "offer", "label": "Offer", "time": "2025-01-02T03:04:05Z"}]})
    wait_offers("exists")
    # The other offer comes back in the same message in which the ignored one would.
    one.request("DELETE", "/rest/cluster/pending/folders", folder="exists", device=other)
    assert offers() == set()
    pair.reconnect()
    wait_offers("exists")
    one.add_folder("offer", "Accepted", test.dir / "offer-here", [other])
    assert one.get(device_path(pair))["ignoredFolders"] == [], "sharing the folder did not end the ignoring"
    wait_offers("exists")
    assert one.events("PendingFoldersChanged"), "there was no event"

    # Now the device itself is unknown to `one` and asks for a connection.
    one.request("DELETE", device_path(pair))
    two.request("PATCH", f"/rest/config/devices/{pair.ids[0]}", {
        "addresses": [f"tcp://127.0.0.1:{one.listen_port}"]})

    def request():
        return one.get("/rest/cluster/pending/devices").get(other)
    asked = wait_for("the request of the other device", request, 90)
    assert asked["name"] == two.get(f"/rest/config/devices/{other}")["name"] and asked["address"], asked
    one.request("DELETE", "/rest/cluster/pending/devices", device=other)
    assert request() is None
    wait_for("the dismissed request to come back", request, 90)
    changed = [event["data"] for event in one.events("PendingDevicesChanged")]
    assert sum(entry["deviceID"] == other for data in changed for entry in data.get("added") or ()) >= 2, changed

    config = one.get("/rest/config")
    config["remoteIgnoredDevices"].append(
        {"deviceID": other, "name": "Other", "address": asked["address"], "time": "2025-01-02T03:04:05Z"})
    one.request("PUT", "/rest/config", config)
    wait_for("the request to disappear", lambda: request() is None)
    for _ in range(2):  # the first attempt can have begun before
        dialled = last_dial(two)
        wait_for(f"another attempt of the other device after {dialled}", lambda: last_dial(two) != dialled, 90)
        assert request() is None, "an ignored device asks again"
    one.request("POST", "/rest/config/devices", {"deviceID": other, "addresses": ["dynamic"]})
    assert one.get("/rest/config")["remoteIgnoredDevices"] == [], "adding the device did not end the ignoring"
    pair.wait_connected()
    assert one.get(device_path(pair))["name"] == asked["name"], "the empty name was not filled"


def last_dial(syncthing):
    return {address: status["when"] for address, status in
            syncthing.get("/rest/system/status")["lastDialStatus"].items()}


def completion(pair, folder):
    found = pair.one.get("/rest/db/completion", folder=folder, device=pair.ids[1])
    return found["remoteState"], found["sequence"]


def wait_completion(pair, folder, state, known):
    """`known` says whether `one` has an index of the folder from `two`."""
    seen = []

    def reached():
        seen[:] = completion(pair, folder)
        return seen[0] == state and (seen[1] > 0) == known
    wait_for(lambda: f"{folder} to be {state}, known={known}, last seen {seen}", reached, 60)


def share(pair, folder, *devices):
    pair.one.request("PATCH", f"/rest/config/folders/{folder}", {
        "devices": [{"deviceID": device, "introducedBy": "", "encryptionPassword": ""}
                    for device in (pair.ids[0], *devices)]})


@rest_check
def state_of_an_offer(test, version):
    """What `one` learns about a folder that it offers, up to the acceptance only from events."""
    pair = Pair(test, version)
    last = max((event["id"] for event in pair.one.events("FolderCompletion")), default=0)
    seen = []

    def wait_event(*expected):
        def reached():
            nonlocal last
            for event in pair.one.events("FolderCompletion", since=last, wait=1):
                last, data = event["id"], event["data"]
                if (data["folder"], data["device"]) == ("offer", pair.ids[1]):
                    seen.append((data["remoteState"], data["sequence"] > 0, data["completion"]))
            return expected in seen
        wait_for(lambda: f"the event {expected}, last seen {seen}", reached, 60)

    write(test.dir / "offer-here/some.txt", "text")
    pair.one.add_folder("offer", "Offer", test.dir / "offer-here", [pair.ids[1]])
    # The state is `unknown` until the other device has answered. With a connection that is too short
    # to be certain to see it. `notSharing` follows before anybody has decided there.
    wait_event("notSharing", False, 0)
    assert {state for state, *_ in seen} <= {"unknown", "notSharing"}, seen
    pair.two.add_folder("offer", "Offer", test.dir / "offer-there", [pair.ids[0]])
    wait_event("valid", True, 100)

    for paused, state in ((True, "paused"), (False, "valid")):
        pair.two.request("PATCH", "/rest/config/folders/offer", {"paused": paused})
        wait_completion(pair, "offer", state, known=True)
    pair.link.cut()
    pair.wait_connected(False)
    wait_completion(pair, "offer", "unknown", known=True)
    # Without a connection it is certain to stay `unknown`.
    pair.one.add_folder("later", "Later", test.dir / "later-here", [pair.ids[1]])
    wait_completion(pair, "later", "unknown", known=False)


@rest_check
def index_of_an_offer(test, version):
    """`sequence` in the completion is above zero when the other device has accepted and synced."""
    pair = Pair(test, version)
    write(test.dir / "offer-here/some.txt", "text")
    pair.one.add_folder("offer", "Offer", test.dir / "offer-here", [pair.ids[1]])
    wait_completion(pair, "offer", "notSharing", known=False)
    pair.two.add_folder("offer", "Offer", test.dir / "offer-there", [pair.ids[0]])
    wait_completion(pair, "offer", "valid", known=True)

    # While the other device still shares the folder, a new offer needs no answer.
    share(pair, "offer")
    wait_completion(pair, "offer", "valid", known=False)
    share(pair, "offer", pair.ids[1])
    wait_completion(pair, "offer", "valid", known=True)

    # The index outlives the end of the sharing on the other device, and not the end of it here.
    pair.two.request("DELETE", "/rest/config/folders/offer")
    wait_completion(pair, "offer", "notSharing", known=True)
    share(pair, "offer")
    wait_completion(pair, "offer", "notSharing", known=False)
    share(pair, "offer", pair.ids[1])
    pair.reconnect()
    wait_completion(pair, "offer", "notSharing", known=False)


@rest_check
def conflict_in_the_disk_events(test, version):
    """A conflict copy is a local change where it is made and a remote change on the other device."""
    pair = Pair(test, version)
    folder = pair.folder("shared")
    write(folder.here / "both.txt", "the same at first")
    folder.expect_same_as(folder.here)
    pair.link.cut()
    pair.wait_connected(False)
    contents = b"written here", b"written there, longer"
    write(folder.here / "both.txt", contents[0])
    write(folder.there / "both.txt", contents[1])
    folder.scan()
    pair.link.restore()
    pair.wait_connected()
    folder.expect_conflict("both.txt", contents, {})
    copy = next(name for name in tree(folder.here) if name != "both.txt")
    author = re.fullmatch(r"both\.sync-conflict-\d{8}-\d{6}-(\w{7})\.txt", copy)[1]
    assert author in [device[:7] for device in pair.ids], copy
    seen = []

    def kinds():
        seen[:] = [[(event["type"], event["data"]["action"], event["data"]["type"])
                    for event in syncthing.events(limit=100, path="/rest/events/disk")
                    if (event["data"]["folder"], event["data"]["path"]) == ("shared", copy)]
                   for syncthing in (pair.one, pair.two)]
        return sorted(entry for entries in seen for entry in entries) == [
            ("LocalChangeDetected", "modified", "file"), ("RemoteChangeDetected", "modified", "file")] and all(seen)
    wait_for(lambda: f"the conflict copy in the disk events of both devices, last seen {seen}", kinds)
