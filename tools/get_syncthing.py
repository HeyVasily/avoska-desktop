#!/usr/bin/env python3
"""Download the pinned Syncthing release for the tests into target/syncthing/<version>/."""
import hashlib
import io
import json
import platform
import sys
import tarfile
import urllib.request
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
EXE = "syncthing.exe" if sys.platform == "win32" else "syncthing"


def pinned():
    return json.loads((ROOT / "tools/syncthing-version.json").read_text(encoding="utf-8"))


def installed_path():
    return ROOT / "target/syncthing" / pinned()["version"] / EXE


def read_executable(archive_name, archive):
    """Only the executable is taken, so no path of the archive is ever used."""
    if archive_name.endswith(".zip"):
        with zipfile.ZipFile(io.BytesIO(archive)) as files:
            name = next(name for name in files.namelist() if name.count("/") == 1 and name.endswith("/" + EXE))
            return files.read(name)
    with tarfile.open(fileobj=io.BytesIO(archive)) as files:
        name = next(name for name in files.getnames() if name.count("/") == 1 and name.endswith("/" + EXE))
        return files.extractfile(name).read()


def main():
    target = installed_path()
    if target.is_file():
        print(target)
        return
    release = pinned()
    asset = release["assets"][f"{sys.platform}-{platform.machine().lower()}"]
    url = f"{release['url']}/{release['version']}/{asset['name']}"
    with urllib.request.urlopen(url, timeout=120) as answer:
        archive = answer.read()
    digest = hashlib.sha256(archive).hexdigest()
    if digest != asset["sha256"]:
        raise SystemExit(f"{asset['name']}: sha256 is {digest}, expected {asset['sha256']}")
    executable = read_executable(asset["name"], archive)
    target.parent.mkdir(parents=True, exist_ok=True)
    partial = target.with_suffix(".partial")
    partial.write_bytes(executable)
    partial.chmod(0o755)
    partial.replace(target)
    print(target)


if __name__ == "__main__":
    main()
