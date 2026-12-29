#!/usr/bin/env python3
"""For a CI machine: the tests left no Syncthing running and did not touch its default directory."""
import os
import sys
from pathlib import Path

import psutil

HOME = Path.home()
if sys.platform == "win32":
    DEFAULTS = [Path(os.environ["LOCALAPPDATA"]) / "Syncthing"]
elif sys.platform == "darwin":
    DEFAULTS = [HOME / "Library/Application Support/Syncthing"]
else:
    DEFAULTS = [HOME / ".local/state/syncthing", HOME / ".config/syncthing"]

problems = [f"{path} exists" for path in DEFAULTS if path.exists()]
for process in psutil.process_iter(["name", "pid"]):
    if (process.info["name"] or "").lower().startswith(("syncthing", "avoska-desktop")):
        problems.append(f"{process.info['name']} ({process.info['pid']}) is running")
print("\n".join(problems) or "nothing is left")
sys.exit(bool(problems))
