"""Two devices for the checks of syncing: `one` is the Syncthing that the application controls, `two`
is an unmodified Syncthing without the application. Everything is judged by the files on the disk."""
import contextlib
import copy
import functools
import hashlib
import os
import re
import shutil
import socket
import sys
import threading
import time
import unicodedata

from get_syncthing import versions
from syncthing_fixture import connect, new_device_id, wait_for

# What Syncthing keeps in a folder for itself. Its temporary files are not here: they have to go away.
OWN = {".stfolder", ".stignore"}


def with_each_version(function):
    """A check as (name, function) for each version of the Syncthing on the other device."""
    return [(f"{function.__name__}_{version}", functools.partial(function, version=version))
            for version in versions()]


def digest(path):
    with open(path, "rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def tree(directory, read=True):
    """{path: None for a directory, (size, SHA-256) for a file}, without the hash if not `read`.

    macOS stores the same name in another Unicode form, which is not a difference."""
    found = {}

    def walk(path, prefix):
        with os.scandir(path) as entries:
            for entry in entries:
                if not prefix and entry.name in OWN:
                    continue
                name = prefix + unicodedata.normalize("NFC", entry.name)
                if entry.is_dir(follow_symlinks=False):
                    found[name] = None
                    walk(entry.path, name + "/")
                else:
                    size = entry.stat(follow_symlinks=False).st_size
                    found[name] = (size, digest(entry.path)) if read else (size,)
    walk(directory, "")
    return found


def difference(found, expected):
    """What to say when two trees differ, None when they do not."""
    parts = {"missing": sorted(expected.keys() - found.keys()), "unexpected": sorted(found.keys() - expected.keys()),
             "different": sorted(name for name in found.keys() & expected.keys() if found[name] != expected[name])}
    return "; ".join(f"{what}: {names[:5]} ({len(names)})" for what, names in parts.items() if names) or None


def with_copies(expected, copies, found):
    """`expected` and one conflict copy for each path of `copies`, whose name comes from the tree `found`."""
    expected = dict(expected)
    for path, entry in copies.items():
        stem, dot, suffix = path.rpartition(".")
        pattern = re.escape(stem) + r"\.sync-conflict-\d{8}-\d{6}-\w{7}" + re.escape(dot + suffix)
        name = next((name for name in found if re.fullmatch(pattern, name)), f"a conflict copy of {path}")
        expected[name] = entry
    return expected


def write(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data if isinstance(data, bytes) else data.encode())


def patiently(task, *arguments):
    """Windows refuses to move or delete a file that a virus scanner or an indexer has open."""
    deadline = time.monotonic() + 10
    while True:
        try:
            return task(*arguments)
        except PermissionError:
            if sys.platform != "win32" or time.monotonic() > deadline:
                raise
            time.sleep(0.1)


def move(path, target):
    patiently(os.rename, path, target)


def delete(path):
    patiently(shutil.rmtree if path.is_dir() else os.remove, path)


def by_id(config):
    """Folders and devices by their identifiers: Syncthing gives them in an order of its own."""
    folders = [folder | {"devices": {device["deviceID"]: device for device in folder["devices"]}}
               for folder in config["folders"]]
    return config | {"folders": {folder["id"]: folder for folder in folders},
                     "devices": {device["deviceID"]: device for device in config["devices"]}}


def differences(before, after, path=""):
    """The places where two configurations differ, without the values: a key can be among them."""
    if isinstance(before, dict) and isinstance(after, dict):
        return [place for key in sorted(before.keys() | after.keys())
                for place in differences(before.get(key), after.get(key), f"{path}/{key}")]
    return [] if before == after else [path]


class Link:
    """The network between the devices: a port that passes everything on to `target`. It can be cut, and
    it can stop in the middle of a transfer, which makes "during a transfer" certain on every machine."""

    def __init__(self, target):
        self.target = target
        self.listener = socket.create_server(("127.0.0.1", 0))
        self.listener.settimeout(0.2)
        self.port = self.listener.getsockname()[1]
        self.changed = threading.Condition()
        self.sockets = set()
        self.up, self.closed, self.holding = True, False, False
        self.left = None  # bytes that may still pass; None is no limit
        self.threads = []
        self.start(self.accept)

    def start(self, task, *arguments):
        self.threads.append(threading.Thread(target=task, args=arguments, daemon=True))
        self.threads[-1].start()

    def accept(self):
        with self.listener:
            while not self.closed:
                try:
                    near = self.listener.accept()[0]
                except TimeoutError:
                    continue
                try:
                    if not self.up:
                        raise OSError("the link is cut")
                    far = socket.create_connection(("127.0.0.1", self.target), 5)
                except OSError:
                    near.close()
                    continue
                far.settimeout(None)
                with self.changed:
                    self.sockets |= {near, far}
                    if not self.up:
                        self.hang_up()
                for ends in ((near, far), (far, near)):
                    self.start(self.relay, *ends)

    def relay(self, source, sink):
        with source:  # only its own thread closes a socket, others shut it down
            with contextlib.suppress(OSError):
                while data := source.recv(1 << 16):
                    self.wait_for_room(source, len(data))
                    sink.sendall(data)
            with self.changed:
                self.sockets.discard(source)
                self.changed.notify_all()
            with contextlib.suppress(OSError):
                sink.shutdown(socket.SHUT_RDWR)

    def wait_for_room(self, source, size):
        with self.changed:
            while self.left is not None and self.left < size:
                if source not in self.sockets:
                    raise OSError("the connection is closed")
                self.holding = True
                self.changed.wait()
            if self.left is not None:
                self.left -= size

    def hang_up(self):
        for end in self.sockets:
            with contextlib.suppress(OSError):
                end.shutdown(socket.SHUT_RDWR)
        self.sockets.clear()
        self.changed.notify_all()

    def drop(self):
        """Ends the connections. New ones can be made at once."""
        with self.changed:
            self.hang_up()

    def hold_after(self, size):
        """Lets `size` more bytes pass and then nothing until `release`."""
        with self.changed:
            self.left, self.holding = size, False

    def release(self):
        with self.changed:
            self.left, self.holding = None, False
            self.changed.notify_all()

    def cut(self):
        with self.changed:
            self.up = False
            self.hang_up()
        self.release()

    def restore(self):
        self.up = True

    def close(self):
        self.closed = True
        self.cut()
        deadline = time.monotonic() + 10
        for thread in self.threads:
            thread.join(max(0, deadline - time.monotonic()))
        assert not any(thread.is_alive() for thread in self.threads), "the link between the devices does not end"


class Pair:
    """Both devices, the network between them and the application with its window."""

    def __init__(self, test, version, connected=True):
        """Not `connected`, the devices do not know each other. `one` reaches `two` as soon as it does."""
        self.test = test
        self.one, self.two = test.syncthing("one"), test.syncthing("two", version=version)
        assert self.two.version() == version, f"the other side is {self.two.version()}, not {version}"
        test.result["versions"] = [self.one.version(), self.two.version()]
        for device in (self.one, self.two):  # the default makes every lost connection a long wait
            device.request("PATCH", "/rest/config/options", {"reconnectionIntervalS": 5})
        self.link = Link(self.two.listen_port)
        test.at_end.append(self.link.close)
        self.ids = self.one.id(), self.two.id()
        if connected:
            connect(self.one, self.two, through=self.link.port)
        else:  # in place of the discovery, which is off
            self.one.request("PATCH", "/rest/config/defaults/device", {
                "addresses": [f"tcp://127.0.0.1:{self.link.port}"]})

    def folder(self, name, kind="sendreceive", **more):
        """A new folder that both devices share; `kind` is its type on the side of the application."""
        here, there = self.test.dir / f"{name}-here", self.test.dir / f"{name}-there"
        self.one.add_folder(name, f"Folder {name}", here, [self.ids[1]], type=kind, **more)
        self.two.add_folder(name, f"Folder {name}", there, [self.ids[0]])
        return SharedFolder(self, name, here, there)

    def wait_connected(self, connected=True):
        seen = []

        def reached():
            seen[:] = [device.get("/rest/system/connections")["connections"].get(other, {}).get("connected", False)
                       for device, other in zip((self.one, self.two), reversed(self.ids))]
            return seen == [connected] * 2
        wait_for(lambda: f"both devices to see connected={connected}, last seen {seen}", reached, 90)

    def reconnect(self):
        """A new connection, on which each device tells the other again what it shares."""
        def started():
            found = self.one.get("/rest/system/connections")["connections"].get(self.ids[1], {})
            return found.get("connected") and found["startedAt"]
        before = started()
        assert before, "there is no connection to replace"
        self.link.drop()
        wait_for("a new connection", lambda: started() not in (False, None, before), 90)
        self.wait_connected()

    # Configuration that was made in Syncthing before

    DEFAULTS = {"rescanIntervalS": 4321, "maxConflicts": 5}  # for new folders

    def seed_configuration(self, shared=None):
        """Gives `one` settings of every kind that the application does not know or show, also in the
        folder `shared` of connected devices. Returns the whole configuration for `configuration_changes`."""
        nas, vault, tablet, phone, stranger = (new_device_id(self.test.dir / name)
                                               for name in ("nas", "vault", "tablet", "phone", "stranger"))
        config = self.one.get("/rest/config")
        wanted = copy.deepcopy(config)
        wanted["options"] |= {"maxSendKbps": 123456, "keepTemporariesH": 48, "trafficClass": 8, "setLowPriority": False,
                              "unackedNotificationIDs": ["someNotification"], "progressUpdateIntervalS": 7}
        wanted["gui"] |= {"theme": "black"}
        wanted["defaults"]["ignores"] = {"lines": ["*.default"]}
        wanted["defaults"]["folder"] |= self.DEFAULTS
        wanted["defaults"]["device"] |= {"compression": "always"}
        when = "2025-01-02T03:04:05Z"
        wanted["remoteIgnoredDevices"] = [
            {"deviceID": stranger, "name": "Stranger", "address": "127.0.0.1:1", "time": when}]
        for device, more in (
                (nas, {"name": "Старый NAS", "introducer": True, "compression": "never", "maxRequestKiB": 2048,
                       "allowedNetworks": ["127.0.0.0/8"], "maxSendKbps": 77,
                       "ignoredFolders": [{"id": "refused", "label": "Refused", "time": when}]}),
                (vault, {"name": "Vault", "untrusted": True}), (tablet, {"name": "Tablet", "introducedBy": nas}),
                (phone, {"name": "Phone", "paused": True})):
            wanted["devices"].append(copy.deepcopy(config["defaults"]["device"])
                                     | {"deviceID": device, "addresses": ["tcp://127.0.0.1:1"]} | more)
        shares = [{"deviceID": self.ids[0]}, {"deviceID": nas}, {"deviceID": tablet, "introducedBy": nas},
                  {"deviceID": vault, "encryptionPassword": "a secret"}]
        wanted["folders"].append(copy.deepcopy(config["defaults"]["folder"]) | {
            "id": "archive", "label": "Archive", "path": str(self.test.dir / "archive"), "type": "sendonly",
            "paused": True, "order": "newestFirst", "maxConflicts": 3, "ignoreDelete": True, "rescanIntervalS": 777,
            "minDiskFree": {"value": 3, "unit": "GB"},
            "versioning": {"type": "staggered", "params": {"maxAge": "864000"}, "cleanupIntervalS": 1800,
                           "fsPath": "", "fsType": "basic"},
            "devices": [{"introducedBy": "", "encryptionPassword": ""} | share for share in shares]})
        folder = next((folder for folder in wanted["folders"] if shared and folder["id"] == shared.id), {})
        folder |= {"versioning": {"type": "simple", "params": {"keep": "7"}, "cleanupIntervalS": 3600, "fsPath": "",
                                  "fsType": "basic"}, "blockPullOrder": "inOrder", "hashers": 1}
        # New settings of the web interface close its port for a moment, sometimes before the answer is
        # sent. After a restart that is over, and `lost` below says whether the settings were taken.
        with contextlib.suppress(ConnectionError):
            self.one.request("PUT", "/rest/config", wanted)
        wait_for("the web interface", self.one.healthy)
        self.one.stop()
        self.one.start()
        if shared:
            self.wait_connected()
        lost = self.configuration_changes(wanted)
        assert not lost, f"Syncthing did not take these settings: {lost}"
        return self.one.get("/rest/config")

    def configuration_changes(self, before, added_folders=()):
        """Where the configuration of `one` is not the same as `before`, apart from new folders."""
        after = self.one.get("/rest/config")
        after["folders"] = [folder for folder in after["folders"] if folder["id"] not in added_folders]
        return differences(by_id(before), by_id(after))

    # The window

    def open_window(self, **environment):
        self.app, self.mcp = self.test.mcp_app(self.one, more_env=environment)
        return self

    def show(self, folder):
        """Opens the files of a folder in the window and waits for them."""
        mark = self.app.mark()
        self.mcp.open_files(self.app, self.one.get(f"/rest/config/folders/{folder.id}")["label"])
        self.app.wait("selected", mark, folder=folder.id)
        self.app.wait("tree", mark)

    def add_in_the_window(self, path=None, name="", has_files=False):
        """A new folder in the directory `path`, or else in the one of the file dialog. Returns it."""
        known = {folder["id"] for folder in self.one.get("/rest/config/folders")}
        self.mcp.close_dialog(self.app)
        self.mcp.open_dialog(self.app, "Add folder", "AddFolder")
        mark = self.app.mark()
        if path:
            self.mcp.set_value("Path on this computer", str(path))
        else:
            self.mcp.click("Choose directory…")
            self.app.wait("picked", mark)
        self.mcp.set_value("Name of the folder", name)
        self.mcp.click("Path on this computer")
        self.mcp.key("Return")
        if has_files:
            self.app.wait("dialog", mark, kind="UseDirectory")
            assert known == {folder["id"] for folder in self.one.get("/rest/config/folders")}, "it is added already"
            self.mcp.click("Use this directory")
            self.app.wait("added", mark, ok=True)
        self.app.wait("dialog", mark, kind="Folder")
        self.mcp.close_dialog(self.app)
        added, = [folder for folder in self.one.get("/rest/config/folders") if folder["id"] not in known]
        return added

    def row(self, name):
        """The label of a row: Syncthing on macOS gives the names in the other Unicode form."""
        forms = [unicodedata.normalize(form, name) for form in ("NFC", "NFD")]
        return wait_for(f"{name!r} in the window", lambda: next(
            (form for form in forms if self.mcp.find_all(form)), None), 20)

    def toggle(self, *names):
        for name in names:
            mark = self.app.mark()
            self.mcp.act(self.row(name))
            self.app.wait("check", mark)

    def apply(self):
        mark = self.app.mark()
        self.mcp.click("Apply")
        self.app.wait("applied", mark, ok=True)

    def pause(self):
        self.mcp.close_dialog(self.app)
        self.mcp.click("Pause syncing")
        self.wait_connected(False)

    def resume(self):
        self.mcp.close_dialog(self.app)
        self.mcp.click("Resume syncing")
        self.wait_connected()


class SharedFolder:
    def __init__(self, pair, folder, here, there):
        self.pair, self.id, self.here, self.there = pair, folder, here, there

    def scan(self):
        """Both devices look at their files. Returns when they have."""
        for device in (self.pair.one, self.pair.two):
            device.wait_idle(self.id)
            device.scan(self.id)

    def unsettled(self, needs):
        """What is still going on, None when both devices know everything of each other and are idle.

        `needs` is how many items each of them knows about and does not have."""
        # In this order: then `two` has told `one` everything, and nothing new came of it since.
        one, two = (device.status(self.id) for device in (self.pair.one, self.pair.two))
        for name, own, other, own_id, needed in (("here", one, two, self.pair.ids[0], needs[0]),
                                                 ("there", two, one, self.pair.ids[1], needs[1])):
            known = (other.get("remoteSequence") or {}).get(own_id, 0)
            if (own["state"], own["needTotalItems"]) != ("idle", needed) or known < own["sequence"]:
                return (f"{name}: {own['state']}, needs {own['needTotalItems']} items instead of {needed}, the other "
                        f"side knows its changes to {known} of {own['sequence']}, errors: {own['pullErrors']}")
        return None

    def expect(self, here, there=None, needs=(0, 0), copies=None, seconds=60):
        """Waits until the devices are done and compares the names and the content of all files.
        `copies` are the files that also have a conflict copy, with the content of that copy.

        That the devices are done proves also that something did not arrive: it had its chance."""
        sides = ("here", self.here, here), ("there", self.there, here if there is None else there)
        seen = None

        def compare(read):
            trees = [tree(directory, read) for _, directory, _ in sides]
            for (name, _, expected), found in zip(sides, trees):
                # The names of the copies come from one side: they have to be the same on both.
                wanted = with_copies(expected, copies or {}, trees[0])
                if not read:
                    wanted = {path: entry and entry[:1] for path, entry in wanted.items()}
                if text := difference(found, wanted):
                    return f"{name}: {text}"
            return None

        def reached():
            nonlocal seen
            try:
                # First without opening the files: Windows would not let Syncthing replace them.
                seen = compare(False) or self.unsettled(needs) or compare(True)
            except OSError as error:  # a file that is replaced or deleted at this moment
                seen = str(error)
            return seen is None
        wait_for(lambda: f"folder {self.id} to be as expected, last seen {seen}", reached, seconds)

    def expect_same_as(self, source, **options):
        """All of `source`, one of the two directories, has to be on the other device too."""
        expected = tree(source)
        self.scan()
        self.expect(expected, **options)

    def expect_conflict(self, path, contents, others):
        """Both devices keep both `contents` of the file `path`, one of them in a conflict copy.
        `others` are the rest of the files."""
        entries = [(len(data), hashlib.sha256(data).hexdigest()) for data in contents]
        wait_for(lambda: f"folder {self.id} to settle, last seen {self.unsettled((0, 0))}",
                 lambda: not self.unsettled((0, 0)), 60)
        won = tree(self.here)[path]
        assert won in entries, f"{path} has none of the two contents"
        self.expect(others | {path: won}, copies={path: entries[1 - entries.index(won)]})
