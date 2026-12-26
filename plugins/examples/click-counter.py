#!/usr/bin/env python3
"""A Knave status-bar item that counts clicks."""
import sys
sys.dont_write_bytecode = True
from client import Client


def main():
    client = Client("click-counter")
    if not client.require("status_bar.add_item"):
        return
    count = 0
    client.send("set_bar_item", text="Clicks 0", tooltip="Click")
    for event in iter(client.receive, None):
        if event["type"] == "bar.clicked":
            count += 1
            print(f"click {count}", flush=True)
            client.send("set_bar_item", text=f"Clicks {count}", tooltip="Click")
        elif event["type"] == "error":
            raise SystemExit(event["error"])


if __name__ == "__main__":
    main()
