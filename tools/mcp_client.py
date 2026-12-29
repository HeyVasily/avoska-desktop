"""Client for the server that the `slint/mcp` build of the application embeds."""
import base64
import json
import urllib.request

from syncthing_fixture import free_port, wait_for

# Slint's private-use code points for keys.
KEYS = {"Up": "\uf700", "Down": "\uf701", "Left": "\uf702", "Right": "\uf703", "Home": "\uf729", "End": "\uf72b",
        "PageUp": "\uf72c", "PageDown": "\uf72d", "Tab": "\t", "space": " ", "Return": "\n"}


class Mcp:
    def __init__(self):
        self.port = free_port()
        self.env = {"SLINT_MCP_PORT": str(self.port)}
        self.opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

    def connect(self):
        def windows():
            try:
                return self.call("list_windows").get("windowHandles")
            except OSError:
                return None
        self.window = wait_for("the MCP server", windows)[0]
        return self

    def content(self, tool, **arguments):
        body = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": arguments}}
        request = urllib.request.Request(f"http://127.0.0.1:{self.port}/mcp", json.dumps(body).encode(),
                                         {"Content-Type": "application/json"})
        with self.opener.open(request, timeout=60) as answer:
            reply = json.load(answer)
        result = reply.get("result")
        if result is None or result.get("isError"):
            raise AssertionError(f"{tool}: {json.dumps(reply)[:300]}")
        return result["content"][0]

    def call(self, tool, **arguments):
        return json.loads(self.content(tool, **arguments).get("text") or "{}")

    def root(self):
        return self.call("get_window_properties", windowHandle=self.window)["rootElementHandle"]

    def find_all(self, label):
        query = [{"matchDescendants": True}, {"matchElementAccessibleLabel": label}]
        found = self.call("query_element_descendants", elementHandle=self.root(), queryStack=query, findAll=True)
        return found.get("elementHandles", [])

    def find(self, label):
        return wait_for(f"an element {label!r}", lambda: next(iter(self.find_all(label)), None), 10)

    def properties(self, label):
        return self.call("get_element_properties", elementHandle=self.find(label))

    def act(self, label, action="Default_"):
        self.call("invoke_accessibility_action", elementHandle=self.find(label), action=action)

    def click(self, label):
        self.call("click_element", elementHandle=self.find(label))

    def set_value(self, label, value):
        self.call("set_element_value", elementHandle=self.find(label), value=value)

    def scroll(self, element, delta):
        self.call("scroll_element", elementHandle=element, deltaX=0, deltaY=delta)

    def key(self, name):
        self.call("dispatch_key_event", windowHandle=self.window, text=KEYS.get(name, name))

    def screenshot(self, path):
        path.write_bytes(base64.b64decode(self.content("take_screenshot", windowHandle=self.window)["data"]))
