"""An isolated Syncthing for the end-to-end tests: a temporary home, loopback addresses only,
everything that talks to other hosts switched off. Its API key is never printed."""
import contextlib
import itertools
import json
import os
import re
import socket
import subprocess
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

import psutil

from get_syncthing import installed_path

OFF = ("globalAnnounceEnabled", "localAnnounceEnabled", "relaysEnabled", "natEnabled",
       "crashReportingEnabled", "startBrowser")


def binary(version=None):
    """SYNCTHING_BIN stands for the default version only, never for one that a check asks for."""
    path = Path(not version and os.environ.get("SYNCTHING_BIN") or installed_path(version))
    if not path.is_file():
        raise SystemExit("run tools/get_syncthing.py or set SYNCTHING_BIN")
    return str(path)


def clean_environment():
    """Without the variables of Syncthing: they win over its options and its configuration, for example
    STGUIADDRESS over the loopback address."""
    return {name: value for name, value in os.environ.items() if not name.startswith("ST")}


PORTS = itertools.count(10_000 + os.getpid() * 997 % 22_000)


def free_port():
    """Not one that the system would choose: it gives those to any connection, also in the time until the
    port is used and while an instance is stopped. The ports are below those. Each process of the tests
    begins at another one, far from the next process, and takes none twice."""
    for port in PORTS:
        with contextlib.suppress(OSError), socket.socket() as probe:
            probe.bind(("127.0.0.1", port))
            return port


def wait_for(what, check, seconds=30, step=0.1):
    """Returns the first true value of `check`. `what` can be a function that says what was last seen."""
    deadline = time.monotonic() + seconds
    while True:
        value = check()
        if value:
            return value
        if time.monotonic() > deadline:
            raise AssertionError(f"timeout after {seconds} s: {what() if callable(what) else what}")
        time.sleep(step)


def stop_tree(process, grace=5):
    """Stops a process started here together with its children."""
    try:
        family = [psutil.Process(process.pid), *psutil.Process(process.pid).children(recursive=True)]
    except psutil.NoSuchProcess:
        family = []
    for member in family:
        try:
            member.terminate()
        except psutil.NoSuchProcess:
            pass
    left = psutil.wait_procs(family, timeout=grace)[1]
    for member in left:
        try:
            member.kill()
        except psutil.NoSuchProcess:
            pass
    process.wait(timeout=10)
    # A child can end later than its parent, and until then it keeps its files and locks.
    left = psutil.wait_procs(left, timeout=10)[1]
    assert not left, f"processes that do not end: {left}"


class Syncthing:
    def __init__(self, directory, version=None):
        """`directory` may hold an instance from an earlier run, for example out of a cache."""
        self.binary = binary(version)
        self.dir = Path(directory)
        self.home = self.dir / "home"
        self.process = None
        self.timeout = 30  # seconds for an answer; a huge folder needs more
        if not (self.home / "config.xml").exists():
            self.home.mkdir(parents=True)
            # Syncthing 1.x would also create a folder in the real home of the user.
            options = ["--skip-port-probing", "--no-default-folder"] if (version or "").startswith("v1.") \
                else ["--no-port-probing"]
            subprocess.run([self.binary, "generate", "--home", str(self.home), *options],
                           env=clean_environment(), check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        config = self.home / "config.xml"
        self.port, self.listen_port = free_port(), free_port()
        xml = config.read_text(encoding="utf-8")
        xml, count = re.subn(r"(<gui.*?<address>)[^<]*", rf"\g<1>127.0.0.1:{self.port}", xml, count=1, flags=re.S)
        assert count == 1
        values = dict.fromkeys(OFF, "false") | {"listenAddress": f"tcp://127.0.0.1:{self.listen_port}",
                                                "urAccepted": "-1", "autoUpgradeIntervalH": "0"}
        for tag, value in values.items():
            xml, count = re.subn(rf"<{tag}>[^<]*</{tag}>", f"<{tag}>{value}</{tag}>", xml)
            assert count, tag
        config.write_text(xml, encoding="utf-8")
        self.key = re.search(r"<apikey>([^<]+)</apikey>", xml).group(1)

    def start(self):
        with open(self.dir / "syncthing.log", "ab") as log:
            self.process = subprocess.Popen(
                [self.binary, "serve", "--home", str(self.home), "--no-browser", "--no-restart", "--no-upgrade"],
                env=clean_environment(), stdout=log, stderr=log)
        wait_for("Syncthing to start", self.healthy, 60)
        return self

    def healthy(self):
        try:
            return bool(self.get("/rest/system/status"))
        except (OSError, urllib.error.URLError):
            return False

    def stop(self):
        if self.process:
            # Syncthing gives its own parts 10 seconds to end, and it saves its configuration then.
            stop_tree(self.process, grace=20)
            self.process = None

    def request(self, method, path, body=None, **query):
        url = f"http://127.0.0.1:{self.port}{path}"
        if query:
            url += "?" + urllib.parse.urlencode(query)
        data = None if body is None else json.dumps(body).encode()
        request = urllib.request.Request(url, data, {"X-API-Key": self.key, "Content-Type": "application/json"},
                                         method=method)
        # An empty handler: no proxy from the environment.
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        with opener.open(request, timeout=self.timeout) as answer:
            text = answer.read()
        return json.loads(text) if text.strip() else None

    def get(self, path, **query):
        return self.request("GET", path, **query)

    def events(self, *kinds, since=0, limit=0, wait=0, path="/rest/events"):
        """Events after the number `since`; waits up to `wait` seconds when there are none.

        Syncthing numbers every set of `kinds` on its own, and begins with the first request for it."""
        query = {"since": since, "limit": limit, "timeout": wait} | ({"events": ",".join(kinds)} if kinds else {})
        return self.get(f"{path}?{urllib.parse.urlencode(query)}") or []

    def version(self):
        return self.get("/rest/system/version")["version"]

    def id(self):
        return self.get("/rest/system/status")["myID"]

    def add_folder(self, folder, label, path, devices=(), **more):
        Path(path).mkdir(parents=True, exist_ok=True)
        self.request("POST", "/rest/config/folders", {
            "id": folder, "label": label, "path": str(path), "type": "sendreceive", "fsWatcherEnabled": False,
            "rescanIntervalS": 86400, "devices": [{"deviceID": device} for device in devices], **more})

    def status(self, folder):
        return self.get("/rest/db/status", folder=folder)

    def was_scanned(self, folder):
        # The zero time of Go stands for never.
        return not self.get("/rest/stats/folder")[folder]["lastScan"].startswith("0001-")

    def wait_idle(self, folder, seconds=60, complete=False):
        """A folder is also idle before its first scan, so that has to be over too."""
        status = None

        def idle():
            nonlocal status
            if not self.was_scanned(folder):
                return None
            status = self.status(folder)
            return status.get("state") == "idle" and (not complete or status["needTotalItems"] == 0) and status
        return wait_for(lambda: f"folder {folder} to be scanned and idle, last seen {status and status['state']}", idle,
                        seconds, 0.2)

    def scan(self, folder, has_error=False):
        """Returns after the scan. Syncthing answers 500 for a folder that `has_error`."""
        try:
            self.request("POST", "/rest/db/scan", folder=folder)
        except urllib.error.HTTPError as error:
            if not (has_error and error.code == 500):
                raise


def new_device_id(directory):
    """The identifier of a device that never runs."""
    config = (Syncthing(directory).home / "config.xml").read_text(encoding="utf-8")
    return re.search(r'<device id="([^"]+)"', config)[1]


def connect(one, two, through=None):
    """Makes the two running instances known to each other. With the port `through`, that is the only
    way between them: `one` connects to it, and `two` has no address of `one`."""
    addresses = [f"tcp://127.0.0.1:{through or two.listen_port}"], \
        ["dynamic"] if through else [f"tcp://127.0.0.1:{one.listen_port}"]
    for here, there, name, address in zip((one, two), (two, one), ("Laptop", "Desktop"), addresses):
        here.request("POST", "/rest/config/devices", {"deviceID": there.id(), "name": name, "addresses": address})
    other = two.id()
    wait_for("the devices to connect", lambda: one.get("/rest/system/connections")["connections"]
             .get(other, {}).get("connected"), 60)
