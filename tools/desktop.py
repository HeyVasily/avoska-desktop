"""Desktop sessions for the end-to-end tests: real windows, keys and clipboard, driven from
outside the application."""
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from syncthing_fixture import stop_tree, wait_for

TOOLS = Path(__file__).resolve().parent
TITLE = "Avoska"
A11Y_SERVICE = "org.a11y.Bus.service"
BUS_CONFIG = """<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:path={runtime}/bus</listen>
  <servicedir>{runtime}/services</servicedir>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"""


class Blocked(Exception):
    """The machine provably does not allow the check. Whatever the application could cause is an
    ordinary failure."""


def run(command, env=None, check=True, timeout=20, **options):
    result = subprocess.run(command, env=env, capture_output=True, text=True, encoding="utf-8", timeout=timeout,
                            **options)
    if check and result.returncode:
        raise AssertionError(f"{command[0]} failed ({result.returncode}): {result.stderr.strip()[:300]}")
    return result.stdout


def osascript(*arguments, timeout=30):
    """Runs a script that controls the application through the accessibility interface of macOS."""
    result = subprocess.run(["osascript", *arguments], capture_output=True, text=True, timeout=timeout)
    refusals = ("not allowed assistive access", "(-1743)", "(-25211)")
    if any(refusal in result.stderr for refusal in refusals):
        raise Blocked(f"macOS does not allow this process to control others: {result.stderr.strip()[:200]}")
    assert result.returncode == 0, f"osascript failed: {result.stderr.strip()[:300]}"
    return result.stdout


class App:
    """The application under test and its state log."""

    def __init__(self, binary, home, output, name, env, args=(), more_env=None, instance="e2e"):
        self.log = Path(output) / f"{name}.log"
        # The labels that the checks look for must not depend on the language of the machine. None
        # removes a variable.
        given = {**env, "AVOSKA_STATE_LOG": "1", "RUST_BACKTRACE": "1", "AVOSKA_LANGUAGE": "en", **(more_env or {})}
        self.env = {name: value for name, value in given.items() if value is not None}
        self.options = ["--syncthing-home", str(home), "--instance", instance]
        self.binary = str(binary)
        with open(self.log, "wb") as log:
            self.process = subprocess.Popen([self.binary, *self.options, *args], env=self.env, stdout=log,
                                            stderr=subprocess.STDOUT)

    def second(self, *args):
        """Runs the application again with the same instance name."""
        subprocess.run([self.binary, *self.options, *args], env=self.env, check=True, timeout=20,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    def output(self):
        return self.log.read_text(encoding="utf-8", errors="replace")

    def events(self, kind=None):
        # The last line can be incomplete.
        lines = self.output().split("\n")[:-1]
        events = [json.loads(line) for line in lines if line.startswith("{")]
        return [event for event in events if kind in (None, event["event"])]

    def noise(self):
        """What the application printed besides the state log."""
        return [line for line in self.output().splitlines() if line and not line.startswith("{")]

    def mark(self):
        return len(self.events())

    def wait(self, kind, since=0, /, seconds=20, **fields):
        def found():
            assert self.process.poll() is None, f"the application ended: {self.noise()[-5:]}"
            for event in self.events()[since:]:
                if event["event"] == kind and all(event.get(key) == value for key, value in fields.items()):
                    return event
        return wait_for(lambda: f"{kind} {fields} in the state log, last seen {self.events(kind)[-1:]}", found, seconds,
                        0.05)

    def stop(self):
        stop_tree(self.process)


class Desktop:
    """The session of the machine itself (Windows and macOS)."""

    kind = sys.platform

    def __init__(self, output):
        self.output = Path(output)
        self.home = tempfile.TemporaryDirectory(prefix="avoska-home-", ignore_cleanup_errors=True)
        self.env = dict(os.environ)
        if sys.platform == "darwin":
            self.env["HOME"] = self.home.name
            # Every real home has it, and the autostart library creates only the directory below.
            (Path(self.home.name) / "Library").mkdir()
        elif sys.platform == "win32":
            # Where the application keeps its file.
            self.env["APPDATA"] = str(Path(self.home.name) / "Roaming")
            Path(self.env["APPDATA"]).mkdir()

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.home.cleanup()

    def screenshot(self, name):
        path = self.output / f"{name}.png"
        if sys.platform == "darwin":
            run(["screencapture", "-x", str(path)])
        else:
            from PIL import ImageGrab
            ImageGrab.grab(all_screens=True).save(path)
        return path

    def screen_size(self):
        from PIL import Image
        path = self.screenshot("screen")
        with Image.open(path) as image:
            size = image.size
        path.unlink()
        return size

    def clipboard_write(self, text):
        if sys.platform == "darwin":
            run(["pbcopy"], input=text, env={**os.environ, "LANG": "en_US.UTF-8"})
        else:
            # The text goes through the environment: console code pages would damage it.
            run(["powershell", "-NoProfile", "-Command", "Set-Clipboard -Value $env:CLIP"],
                env={**os.environ, "CLIP": text}, timeout=60)

    def clipboard_read(self):
        if sys.platform == "darwin":
            return run(["pbpaste"], env={**os.environ, "LANG": "en_US.UTF-8"})
        script = "[Console]::OutputEncoding = [Text.Encoding]::UTF8; Get-Clipboard -Raw"
        return run(["powershell", "-NoProfile", "-Command", script], timeout=60).rstrip("\r\n")

    def window(self, app):
        """The visible top-level window of the application."""
        if sys.platform == "darwin":
            return next(iter(macos_windows(app.process.pid, layer=0, on_screen=True)), None)
        import ctypes
        from ctypes import wintypes
        user32 = ctypes.windll.user32
        found = []

        @ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
        def visit(handle, _):
            pid = wintypes.DWORD()
            user32.GetWindowThreadProcessId(wintypes.HWND(handle), ctypes.byref(pid))
            title = ctypes.create_unicode_buffer(100)
            user32.GetWindowTextW(wintypes.HWND(handle), title, 100)
            if pid.value == app.process.pid and title.value == TITLE and user32.IsWindowVisible(wintypes.HWND(handle)):
                found.append(handle)
            return True

        user32.EnumWindows(visit, 0)
        return found[0] if found else None

    def activate(self, app):
        window = wait_for("the window", lambda: self.window(app))
        if sys.platform == "darwin":
            osascript("-e", f'tell application "System Events" to set frontmost of '
                            f'(first process whose unix id is {app.process.pid}) to true')
            return
        import ctypes
        from ctypes import wintypes
        user32 = ctypes.windll.user32
        user32.GetForegroundWindow.restype = wintypes.HWND
        user32.SetForegroundWindow(wintypes.HWND(window))
        time.sleep(0.3)
        assert user32.GetForegroundWindow() == window, "cannot bring the window to the front"

    def fill_screen(self, app):
        """The window opens in its usual size also when the screen is smaller. Then a part of it is
        outside, where no change can be seen."""
        import ctypes
        from ctypes import wintypes
        window = wait_for("the window", lambda: self.window(app))
        ctypes.windll.user32.ShowWindow(wintypes.HWND(window), 3)  # SW_MAXIMIZE
        time.sleep(1)

    def close(self, app):
        """What a click on the close button of the window does. Needs no focus."""
        window = wait_for("the window", lambda: self.window(app))
        if sys.platform == "win32":
            import ctypes
            from ctypes import wintypes
            ctypes.windll.user32.PostMessageW(wintypes.HWND(window), 0x0010, 0, 0)  # WM_CLOSE
        else:
            osascript("-e", 'tell application "System Events" to click (first button of window 1 of (first '
                            f'process whose unix id is {app.process.pid}) whose subrole is "AXCloseButton")')

    def region(self, app, image):
        """The part of a screenshot that shows the window: left, top, right, bottom."""
        window = wait_for("the window", lambda: self.window(app))
        if sys.platform == "darwin":
            import Quartz
            bounds = window["kCGWindowBounds"]
            # Bounds are in points, the screenshot is in pixels.
            scale = image.width / Quartz.CGDisplayBounds(Quartz.CGMainDisplayID()).size.width
            left, top = bounds["X"], bounds["Y"]
            return tuple(round(value * scale) for value in
                         (left, top, left + bounds["Width"], top + bounds["Height"]))
        import ctypes
        from ctypes import wintypes
        rectangle = wintypes.RECT()
        assert ctypes.windll.user32.GetWindowRect(wintypes.HWND(window), ctypes.byref(rectangle))
        return rectangle.left, rectangle.top, rectangle.right, rectangle.bottom

    def key(self, combination):
        """Presses for example `Down` or `ctrl+v`; ctrl is Command on macOS."""
        *modifiers, name = combination.split("+")
        if sys.platform == "darwin":
            macos_key(modifiers, name)
        else:
            import ctypes
            codes = {"ctrl": 0x11, "shift": 0x10, "Tab": 0x09, "Down": 0x28, "Up": 0x26, "Right": 0x27, "Left": 0x25,
                     "space": 0x20, "Return": 0x0D, "Caps_Lock": 0x14, "Escape": 0x1B, "Home": 0x24, "End": 0x23}
            extended = {"Down", "Up", "Right", "Left", "Home", "End"}
            keys = [*modifiers, name]
            for up in (0, 2):
                for key in reversed(keys) if up else keys:
                    flags = up | (1 if key in extended else 0)
                    ctypes.windll.user32.keybd_event(codes.get(key) or ord(key.upper()), 0, flags, 0)
        time.sleep(0.15)


class NoDesktop(Desktop):
    """For checks without a window."""

    kind = "none"

    def screen_size(self):
        return None

    def screenshot(self, name):
        """Nothing: the screen belongs to somebody else."""


def windows_tray_buttons():
    """The number of icons in the notification area, also of those behind the arrow."""
    import ctypes
    from ctypes import wintypes
    user32 = ctypes.windll.user32
    user32.FindWindowExW.restype = wintypes.HWND
    user32.FindWindowExW.argtypes = [wintypes.HWND, wintypes.HWND, wintypes.LPCWSTR, wintypes.LPCWSTR]
    user32.SendMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
    bars = 0
    count = 0
    for path in (("Shell_TrayWnd", "TrayNotifyWnd", "SysPager", "ToolbarWindow32"),
                 ("NotifyIconOverflowWindow", "ToolbarWindow32")):
        window = None
        for name in path:
            window = user32.FindWindowExW(window, None, name, None)
            if not window:
                break
        if window:
            bars += 1
            count += user32.SendMessageW(window, 0x0418, 0, 0)  # TB_BUTTONCOUNT
    if not bars:
        raise Blocked("there is no notification area")
    return count


def native_elements(app, window):
    """Roles, names and check states that the accessibility interface of Windows or macOS gives.

    The first call can find a placeholder only: it makes the application build its elements."""
    if sys.platform == "win32":
        script = """
[Console]::OutputEncoding = [Text.Encoding]::UTF8
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$root = [Windows.Automation.AutomationElement]::FromHandle([IntPtr][long]$env:WINDOW)
$all = $root.FindAll('Descendants', [Windows.Automation.Condition]::TrueCondition)
ConvertTo-Json -Compress -Depth 4 @($all | ForEach-Object {
    $toggle = $null
    $has = $_.TryGetCurrentPattern([Windows.Automation.TogglePattern]::Pattern, [ref]$toggle)
    $checked = $null
    if ($has) { $checked = "$($toggle.Current.ToggleState)" }
    @{ role = $_.Current.ControlType.ProgrammaticName; name = $_.Current.Name; enabled = $_.Current.IsEnabled
       checked = $checked; patterns = @($_.GetSupportedPatterns() | ForEach-Object { $_.ProgrammaticName }) }
})"""
        return json.loads(run(["powershell", "-NoProfile", "-Command", script],
                              env={**os.environ, "WINDOW": str(window)}, timeout=90))
    # Element by element, because one that cannot be read makes `entireContents` fail as a whole.
    script = f"""
const process = Application("System Events").processes.whose({{unixId: {app.process.pid}}})[0];
const read = (element, name) => {{ try {{ return element[name](); }} catch (error) {{ return null; }} }};
const attributes = element => {{
    try {{ return element.attributes().map(it => `${{read(it, "name")}}: ${{read(it, "value")}}`); }}
    catch (error) {{ return String(error); }}
}};
const found = [];
const walk = (element, parent) => {{
    const entry = {{
        role: read(element, "role"), title: read(element, "title"), description: read(element, "description"),
        help: read(element, "help"), enabled: read(element, "enabled"), checked: read(element, "value") }};
    if (parent.title === "Files") entry.attributes = attributes(element);
    found.push(entry);
    let children = [];
    try {{ children = element.uiElements(); }} catch (error) {{ entry.error = String(error); }}
    children.forEach(child => walk(child, entry));
}};
walk(process.windows[0], {{}});
JSON.stringify(found);"""
    elements = json.loads(osascript("-l", "JavaScript", "-e", script, timeout=90))
    for element in elements:
        # A text has its name in the value. The description falls back to the kind, such as "group".
        names = (element["title"], element["checked"], element["description"])
        element["name"] = next((name for name in names if name and isinstance(name, str)), None)
    return elements


def macos_windows(pid, layer, on_screen=False):
    import Quartz
    options = Quartz.kCGWindowListOptionOnScreenOnly if on_screen else Quartz.kCGWindowListOptionAll
    windows = Quartz.CGWindowListCopyWindowInfo(options, Quartz.kCGNullWindowID) or []
    return [window for window in windows
            if window.get("kCGWindowOwnerPID") == pid and window.get("kCGWindowLayer") == layer]


def macos_key(modifiers, name):
    """Real key transitions, also for the modifiers.

    Adapted from tools/desktop_probe.py of https://github.com/HeyVasily/rust-desktop-comparison,
    Copyright (c) 2026 HeyVasily, MIT License (LICENSES/MIT-rust-desktop-comparison.txt).
    """
    import Quartz
    if not Quartz.CGPreflightPostEventAccess():
        raise Blocked("macOS does not allow this process to send keys")
    codes = {"a": 0, "c": 8, "v": 9, "Tab": 48, "space": 49, "Return": 36, "Left": 123, "Right": 124, "Down": 125,
             "Up": 126, "Escape": 53, "Home": 115, "End": 119}
    masks = {"ctrl": (55, Quartz.kCGEventFlagMaskCommand), "shift": (56, Quartz.kCGEventFlagMaskShift)}

    def post(code, down, flags, modifier=False):
        event = Quartz.CGEventCreateKeyboardEvent(None, code, down)
        if modifier:
            Quartz.CGEventSetType(event, Quartz.kCGEventFlagsChanged)
        Quartz.CGEventSetFlags(event, flags)
        Quartz.CGEventPost(Quartz.kCGHIDEventTap, event)
        time.sleep(0.03)

    flags = 0
    for modifier in modifiers:
        flags |= masks[modifier][1]
        post(masks[modifier][0], True, flags, modifier=True)
    post(codes[name], True, flags)
    post(codes[name], False, flags)
    for modifier in reversed(modifiers):
        flags &= ~masks[modifier][1]
        post(masks[modifier][0], False, flags, modifier=True)


def x11_close(display, window):
    """Asks the window manager to close the window, as a panel does (_NET_CLOSE_WINDOW)."""
    import ctypes

    class ClientMessage(ctypes.Structure):
        _fields_ = [("type", ctypes.c_int), ("serial", ctypes.c_ulong), ("send_event", ctypes.c_int),
                    ("display", ctypes.c_void_p), ("window", ctypes.c_ulong), ("message_type", ctypes.c_ulong),
                    ("format", ctypes.c_int), ("data", ctypes.c_long * 5), ("padding", ctypes.c_long * 24)]

    x11 = ctypes.CDLL("libX11.so.6")
    x11.XOpenDisplay.restype = ctypes.c_void_p
    x11.XDefaultRootWindow.argtypes = x11.XCloseDisplay.argtypes = [ctypes.c_void_p]
    x11.XDefaultRootWindow.restype = ctypes.c_ulong
    x11.XInternAtom.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int]
    x11.XInternAtom.restype = ctypes.c_ulong
    x11.XSendEvent.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_long, ctypes.c_void_p]
    connection = x11.XOpenDisplay(display.encode())
    assert connection, "cannot connect to the display"
    message = ClientMessage(type=33, window=window, format=32,  # ClientMessage
                            message_type=x11.XInternAtom(connection, b"_NET_CLOSE_WINDOW", 0))
    message.data[1] = 2  # sent by a panel
    masks = 1 << 19 | 1 << 20  # SubstructureNotify, SubstructureRedirect
    x11.XSendEvent(connection, x11.XDefaultRootWindow(connection), 0, masks, ctypes.byref(message))
    x11.XCloseDisplay(connection)


class LinuxDesktop(Desktop):
    """A private session: own message bus, display, home and runtime directory."""

    def __init__(self, kind, output, size=(1280, 800)):
        super().__init__(output)
        self.kind = kind
        self.size = size
        self.children = []
        self.runtime = tempfile.TemporaryDirectory(prefix="avoska-run-", ignore_cleanup_errors=True)
        for name in ("DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "XDG_CONFIG_HOME", "XDG_STATE_HOME",
                     "XDG_CURRENT_DESKTOP", "AT_SPI_BUS_ADDRESS"):
            self.env.pop(name, None)
        self.env.update(HOME=self.home.name, XDG_RUNTIME_DIR=self.runtime.name, XDG_SESSION_TYPE=kind,
                        LANG="C.UTF-8", LIBGL_ALWAYS_SOFTWARE="1", GSETTINGS_BACKEND="memory")
        self.watcher = None

    def __enter__(self):
        try:
            self.start()
        except BaseException:
            self.__exit__()
            raise
        return self

    def start(self):
        # Only accessibility can be started on demand: other services, such as portals, would
        # outlive the session and make the result depend on what is installed.
        services = Path(self.runtime.name) / "services"
        services.mkdir()
        (services / A11Y_SERVICE).write_bytes((Path("/usr/share/dbus-1/services") / A11Y_SERVICE).read_bytes())
        config = Path(self.runtime.name) / "bus.conf"
        config.write_text(BUS_CONFIG.format(runtime=self.runtime.name), encoding="utf-8")
        bus = self.launch("bus", ["dbus-daemon", f"--config-file={config}", "--nofork", "--print-address=1"])
        address = wait_for("the message bus", lambda: bus.read_text().partition("\n")[0])
        self.env["DBUS_SESSION_BUS_ADDRESS"] = address
        if self.kind == "x11":
            size = "{}x{}x24".format(*self.size)
            # Without -noreset the server starts over when its last client leaves. The polling below
            # could cause that just when openbox connects.
            display = self.launch("display", ["Xvfb", "-displayfd", "1", "-screen", "0", size, "-nolisten", "tcp",
                                              "-noreset"], errors=False)
            self.env["DISPLAY"] = ":" + wait_for("Xvfb", lambda: display.read_text().strip())
            self.launch("window-manager", ["openbox"])
            wait_for("openbox", lambda: "window id" in run(["xprop", "-root", "_NET_SUPPORTING_WM_CHECK"], self.env))
            # The first synthetic key changes the keyboard mapping. Openbox then sets up its
            # shortcuts again and can miss a shortcut meanwhile, with any application.
            self.key("Shift_L")
            time.sleep(0.5)
        else:
            compositor = {**self.env, "WLR_BACKENDS": "headless", "WLR_RENDERER": "pixman",
                          "WLR_HEADLESS_OUTPUTS": "1", "WLR_LIBINPUT_NO_DEVICES": "1", "WLR_XWAYLAND": "0"}
            self.launch("window-manager", ["labwc"], compositor)
            sockets = wait_for("labwc", lambda: [path for path in Path(self.runtime.name).glob("wayland-*")
                                                 if path.is_socket()])
            self.env["WAYLAND_DISPLAY"] = sockets[0].name
            if self.size != (1280, 800):  # about the size that labwc starts with
                if not shutil.which("wlr-randr"):
                    raise Blocked("wlr-randr is not installed, it sets the size of the screen")
                run(["wlr-randr", "--output", "HEADLESS-1", "--custom-mode", "{}x{}".format(*self.size)], self.env)
                wait_for("the size of the screen", lambda: self.screen_size() == self.size)
        self.notifications = self.launch("notifications", ["/usr/bin/python3", str(TOOLS / "notify_sink.py")])
        wait_for("the notification service", lambda: "READY" in self.notifications.read_text())
        self.start_watcher()

    def launch(self, name, command, env=None, errors=True):
        path = self.output / f"session-{name}.log"
        with open(path, "wb") as log:
            process = subprocess.Popen(command, env=env or self.env, stdout=log, start_new_session=True,
                                       stderr=subprocess.STDOUT if errors else subprocess.DEVNULL)
        self.children.append(process)
        return path

    def start_watcher(self):
        """The stand-in for a desktop panel with a tray."""
        self.tray_log = self.launch("tray", ["/usr/bin/python3", str(TOOLS / "sni_watcher.py")])
        self.watcher = self.children[-1]
        wait_for("the tray host", lambda: "READY" in self.tray_log.read_text())

    def stop_watcher(self):
        self.children.remove(self.watcher)
        stop_tree(self.watcher)

    def __exit__(self, *_):
        for child in reversed(self.children):
            try:
                os.killpg(child.pid, signal.SIGTERM)
                child.wait(timeout=5)
            except ProcessLookupError:
                child.wait()
            except subprocess.TimeoutExpired:
                os.killpg(child.pid, signal.SIGKILL)
                child.wait()
        self.children.clear()
        self.runtime.cleanup()
        super().__exit__()

    # Windows

    def x11_windows(self, *options):
        found = run(["xdotool", "search", *options, "--name", f"^{TITLE}$"], self.env, check=False).split()
        # The window manager's frame can carry the same title; only the client has a class.
        return [window for window in found
                if "avoska" in run(["xprop", "-id", window, "WM_CLASS"], self.env, check=False)]

    def window(self, app):
        if self.kind == "x11":
            return next(iter(self.x11_windows("--onlyvisible")), None)
        found = subprocess.run(["wlrctl", "toplevel", "find", f"title:{TITLE}"], env=self.env, timeout=10,
                               capture_output=True)
        return TITLE if found.returncode == 0 else None

    def is_minimized(self):
        if self.kind == "x11":
            return any("_NET_WM_STATE_HIDDEN" in run(["xprop", "-id", window, "_NET_WM_STATE"], self.env)
                       for window in self.x11_windows())
        found = subprocess.run(["wlrctl", "toplevel", "find", f"title:{TITLE}", "state:minimized"], env=self.env,
                               timeout=10, capture_output=True)
        return found.returncode == 0

    def activate(self, app):
        window = wait_for("the window", lambda: self.window(app))
        if self.kind == "x11":
            run(["xdotool", "windowactivate", "--sync", window], self.env)
        else:
            run(["wlrctl", "toplevel", "focus", f"title:{TITLE}"], self.env)
        time.sleep(0.2)

    def fill_screen(self, app):
        """Full screen on Wayland. SLINT_FULLSCREEN asks before the window is there, and labwc 0.7
        of Ubuntu 24.04 does not follow that."""
        wait_for("the window", lambda: self.window(app))
        run(["wlrctl", "toplevel", "fullscreen", f"title:{TITLE}"], self.env)
        time.sleep(0.5)

    def close(self, app):
        """What a click on the close button of the window does. Needs no focus."""
        if self.kind == "x11":
            x11_close(self.env["DISPLAY"], int(wait_for("the window", lambda: self.window(app))))
        else:
            # wlrctl can crash after it has sent the request, when the window changes meanwhile.
            # The callers check what the application did with it.
            run(["wlrctl", "toplevel", "close", f"title:{TITLE}"], self.env, check=False)

    def region(self, app, image):
        if self.kind == "wayland":
            # Wayland tells nobody where a window is; the checks that ask show it full screen.
            return 0, 0, *image.size
        geometry = run(["xdotool", "getwindowgeometry", "--shell", self.window(app)], self.env)
        values = dict(line.split("=") for line in geometry.split())
        left, top = int(values["X"]), int(values["Y"])
        return left, top, left + int(values["WIDTH"]), top + int(values["HEIGHT"])

    def screenshot(self, name):
        path = self.output / f"{name}.png"
        run(["import", "-window", "root", str(path)] if self.kind == "x11" else ["grim", str(path)], self.env)
        return path

    # Input and clipboard

    def key(self, combination):
        if self.kind == "x11":
            run(["xdotool", "key", combination], self.env)
        else:
            *modifiers, name = combination.split("+")
            # A physical modifier sends its key and the new modifier state. Slint takes a pressed
            # modifier only from the key, which `-M` alone does not send.
            keys = {"ctrl": "Control_L", "shift": "Shift_L"}
            held, released = [], []
            for modifier in modifiers:
                key = keys.get(modifier)
                held += [*(["-P", key] if key else []), "-M", modifier]
                released = ["-m", modifier, *(["-p", key] if key else []), *released]
            # A pause: the compositor has to take over the key map of this new keyboard.
            run(["wtype", "-s", "60", *held, *(["-k", name] if len(name) > 1 else [name]), *released, "-s", "30"],
                self.env)
        time.sleep(0.15)

    def paste_with_caps_lock(self):
        if self.kind == "x11":
            self.key("Caps_Lock")
            self.key("ctrl+v")
            self.key("Caps_Lock")
        else:
            self.key("capslock+ctrl+v")

    def clipboard_write(self, text):
        command = ["xclip", "-selection", "clipboard", "-in"] if self.kind == "x11" else ["wl-copy"]
        # Both leave a process behind that owns the clipboard; its output must not be waited for.
        subprocess.run(command, input=text.encode(), env=self.env, check=True, timeout=10, stdout=subprocess.DEVNULL,
                       stderr=subprocess.DEVNULL)
        wait_for("the clipboard", lambda: self.clipboard_read() == text)

    def clipboard_read(self):
        command = ["xclip", "-selection", "clipboard", "-out"] if self.kind == "x11" else ["wl-paste", "--no-newline"]
        return run(command, self.env, check=False)

    # Message bus

    def call(self, name, path, interface, method, arguments=None):
        from gi.repository import Gio
        flags = Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION
        bus = Gio.DBusConnection.new_for_address_sync(self.env["DBUS_SESSION_BUS_ADDRESS"], flags, None, None)
        try:
            answer = bus.call_sync(name, path, interface, method, arguments, None, Gio.DBusCallFlags.NONE, 5000, None)
            return answer.unpack()
        finally:
            bus.close_sync(None)

    def tray_items(self):
        items = []
        for line in self.tray_log.read_text().splitlines():
            action, _, item = line.partition(" ")
            if action == "REGISTER":
                items.append(item)
            elif action == "UNREGISTER":
                items.remove(item)
        return items

    def tray_item(self):
        return wait_for("a tray icon", lambda: next(iter(self.tray_items()), None))

    def click_tray(self):
        from gi.repository import GLib
        self.call(self.tray_item(), "/StatusNotifierItem", "org.kde.StatusNotifierItem", "Activate",
                  GLib.Variant("(ii)", (0, 0)))

    def tray_property(self, name):
        from gi.repository import GLib
        return self.call(self.tray_item(), "/StatusNotifierItem", "org.freedesktop.DBus.Properties", "Get",
                         GLib.Variant("(ss)", ("org.kde.StatusNotifierItem", name)))[0]

    def tray_menu(self):
        """Labels of the menu entries with their numbers and whether they can be chosen."""
        from gi.repository import GLib
        menu = self.tray_property("Menu")
        layout = self.call(self.tray_item(), menu, "com.canonical.dbusmenu", "GetLayout",
                           GLib.Variant("(iias)", (0, -1, [])))[1]
        return {entry[1]["label"].replace("__", "_"): (entry[0], entry[1].get("enabled", True))
                for entry in layout[2] if "label" in entry[1]}

    def choose_in_tray(self, label):
        from gi.repository import GLib
        number, enabled = wait_for(f"{label} in the tray menu", lambda: self.tray_menu().get(label))
        assert enabled, f"{label} is disabled"
        self.call(self.tray_item(), self.tray_property("Menu"), "com.canonical.dbusmenu", "Event",
                  GLib.Variant("(isvu)", (number, "clicked", GLib.Variant("i", 0), 0)))
