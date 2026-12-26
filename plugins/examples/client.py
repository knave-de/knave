"""Minimal client for the Knave plugin socket."""
import json
import os
from pathlib import Path
import socket
import sys


class Client:
    def __init__(self, plugin):
        inherited = os.environ.get("KNAVE_PLUGIN_FD")
        if inherited is not None:
            self.socket = socket.socket(fileno=int(inherited))
            credential = None
        else:
            endpoint = (
                Path(os.environ["XDG_RUNTIME_DIR"]) / "knave"
                / f'plugins-{os.environ["WAYLAND_DISPLAY"]}' / "clients.sock"
            )
            config_home = Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config")
            credential = (
                config_home / "knave" / "plugin-credentials" / plugin
            ).read_text()
            self.socket = socket.socket(socket.AF_UNIX)
            self.socket.connect(str(endpoint))
        self.reader = self.socket.makefile("r", encoding="utf-8")
        self.send("hello", version=1, plugin=plugin, credential=credential)
        response = self.receive()
        if response["type"] != "ready":
            sys.exit(response.get("error", "Knave rejected the connection"))

    def send(self, kind, **data):
        self.socket.sendall((json.dumps({"type": kind, **data}) + "\n").encode())

    def receive(self):
        line = self.reader.readline()
        if not line:
            raise SystemExit("Knave plugin connection closed")
        return json.loads(line)

    def require(self, grant):
        self.send("request_grant", grant=grant)
        response = self.receive()
        if not response.get("granted"):
            print(f"Waiting for {grant}", flush=True)
        return response.get("granted", False)
