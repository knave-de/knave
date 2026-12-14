# Server-side window titlebars

## Decision

Villain's server-side titlebars are enabled by default and controlled by
`[compositor.titlebar] enabled` (default `true`, live-reloadable via `knave reload`).
Villain always honors the decoration mode negotiated by Wayland clients: a client
with an `xdg-decoration` object defaults to `ServerSide` until it requests
`ClientSide`, and destroying the object returns the window to `ClientSide` on the
next commit. When `enabled = true`, Villain draws a server titlebar for
`ServerSide` Wayland windows and for managed XWayland windows unless Motif hints
disable it. When `enabled = false`, Villain disables server-side titlebars for
all windows while continuing to negotiate `ServerSide` with SSD-capable
`xdg-decoration` clients (borderless SSD), so those clients do not draw fallback
client-side titlebars. Explicit CSD clients and clients without an
`xdg-decoration` object keep their own chrome. Fullscreen and override-redirect
windows never have a server titlebar.

A server titlebar reserves up to 34 logical pixels and offers minimize,
maximize/restore, and close. Overview offers the same actions plus float/tile
for each hovered window in the main workspace preview, including CSD windows.

## Ownership and rollout

Villain owns geometry, decoration negotiation, and window actions. Shell owns
the themed overview controls. The private desktop snapshot carries the preview
geometry, and Shell sends the selected action with the window ID. Deploy the
matched Knave build and restart the session. Rollback uses the prior build.
The session's GTK layout is described in [the window-control policy](0019-session-window-controls-policy.md).
