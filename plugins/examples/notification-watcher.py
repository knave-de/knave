#!/usr/bin/env python3
"""Print titles from new Knave notifications."""

import sys
sys.dont_write_bytecode = True
from client import Client


def main():
    client = Client("notification-watcher")
    grant = "notifications.read_titles"
    if not client.require(grant):
        return
    client.send("subscribe", grant=grant)
    print(client.receive()["type"], flush=True)
    for event in iter(client.receive, None):
        if event["type"] == "notification.posted":
            print(event["title"], flush=True)
        elif event["type"] == "error":
            print(event["error"], file=sys.stderr, flush=True)


if __name__ == "__main__":
    main()
