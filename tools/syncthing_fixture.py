"""An isolated Syncthing for the end-to-end tests: a temporary home, loopback addresses only,
everything that talks to other hosts switched off. Its API key is never printed."""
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


def binary():
    path = Path(os.environ.get("SYNCTHING_BIN") or installed_path())
    if not path.is_file():
        raise SystemExit("run tools/get_syncthing.py or set SYNCTHING_BIN")
    return str(path)


def free_port():
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def wait_for(what, check, seconds=30, step=0.1):
    """Returns the first true value of `check`."""
    deadline = time.monotonic() + seconds
    while True:
        value = check()
        if value:
            return value
        if time.monotonic() > deadline:
            raise AssertionError(f"timeout after {seconds} s: {what}")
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
    for member in psutil.wait_procs(family, timeout=grace)[1]:
        try:
            member.kill()
        except psutil.NoSuchProcess:
            pass
    process.wait(timeout=10)


class Syncthing:
    def __init__(self, directory):
        """`directory` may hold an instance from an earlier run, for example out of a cache."""
        self.dir = Path(directory)
        self.home = self.dir / "home"
        self.process = None
        if not (self.home / "config.xml").exists():
            self.home.mkdir(parents=True)
            subprocess.run([binary(), "generate", "--home", str(self.home), "--no-port-probing"],
                           check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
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
                [binary(), "serve", "--home", str(self.home), "--no-browser", "--no-restart", "--no-upgrade"],
                stdout=log, stderr=log)
        wait_for("Syncthing to start", self.healthy, 60)
        return self

    def healthy(self):
        try:
            return bool(self.get("/rest/system/status"))
        except (OSError, urllib.error.URLError):
            return False

    def stop(self):
        if self.process:
            stop_tree(self.process)
            self.process = None

    def request(self, method, path, body=None, timeout=600, **query):
        url = f"http://127.0.0.1:{self.port}{path}"
        if query:
            url += "?" + urllib.parse.urlencode(query)
        data = None if body is None else json.dumps(body).encode()
        request = urllib.request.Request(url, data, {"X-API-Key": self.key, "Content-Type": "application/json"},
                                         method=method)
        # An empty handler: no proxy from the environment.
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        with opener.open(request, timeout=timeout) as answer:
            text = answer.read()
        return json.loads(text) if text.strip() else None

    def get(self, path, **query):
        return self.request("GET", path, **query)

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
        def idle():
            if not self.was_scanned(folder):
                return None
            status = self.status(folder)
            return status.get("state") == "idle" and (not complete or status["needTotalItems"] == 0) and status
        return wait_for(f"folder {folder} to be scanned and idle", idle, seconds, 0.2)

    def scan(self, folder):
        try:
            self.request("POST", "/rest/db/scan", folder=folder)
        except urllib.error.HTTPError as error:
            if error.code != 500:  # a folder with an error
                raise


def connect(one, two):
    """Makes the two running instances known to each other."""
    for here, there, name in ((one, two, "Laptop"), (two, one, "Desktop")):
        here.request("POST", "/rest/config/devices", {
            "deviceID": there.id(), "name": name, "addresses": [f"tcp://127.0.0.1:{there.listen_port}"]})
    other = two.id()
    wait_for("the devices to connect", lambda: one.get("/rest/system/connections")["connections"]
             .get(other, {}).get("connected"), 60)
