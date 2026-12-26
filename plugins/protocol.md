# Knave plugin protocol 1

Use UTF-8 JSON objects delimited by newlines over a connected Unix stream
socket. A client frame may use up to 8,192 bytes including its newline. A
managed client opens `KNAVE_PLUGIN_FD` as a bidirectional socket. A
self-started client connects to
`$XDG_RUNTIME_DIR/knave/plugins-$WAYLAND_DISPLAY/clients.sock` and supplies the
credential issued during pairing. Keep this credential private.

Send this first, substituting the registered ID and paired credential. Omit
the credential on an inherited connection.

```json
{"type":"hello","version":1,"plugin":"example","credential":"..."}
```

Knave answers `{"type":"ready","version":1}` or sends an `error` frame and
closes the connection. An error frame includes a human-readable `error` field.

## Grants

Send `{"type":"request_grant","grant":"notifications.read_titles"}` to request
access. The immediate response is of type `grant` and includes the requested
`grant` and boolean `granted`. If the user approves later, the client can try
the corresponding operation again.

| Grant | Operations |
| --- | --- |
| `notifications.read_titles` | Send `subscribe` with this grant. Knave acknowledges it with `subscribed` and the grant name, then sends `notification.posted` frames with a `title` string. |
| `workspaces.read` | Send `current_workspace` for a `workspace.current` frame. Send `subscribe` with this grant for subsequent `workspace.changed` frames. Both workspace frames carry the numeric `workspace` ID or null. |
| `status_bar.add_item` | Send `set_bar_item` with `text`, optional themed icon name `icon`, and optional `tooltip`. Each connection owns one item and can replace it or send `clear_bar_item`. Knave acknowledges either operation with `bar.updated`. Pointer input produces `bar.clicked` with a Linux input button code. |

Subscriptions are live. Reconnecting or subscribing again does not replay
events. Subscribe before querying workspace state if you need both. Knave
removes items on disconnect or revocation. Queue overflow or write timeout
disconnects a slow reader. Reconnect, authenticate and subscribe again.
