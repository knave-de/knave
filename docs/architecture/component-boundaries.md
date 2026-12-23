# Component boundaries

Knave owns the user-facing desktop environment. Villain owns compositor and
window-manager behavior. The boundary is explicit even while both projects
are developed together.

| Component | Owns |
| --- | --- |
| `knave-session` | Session startup, supervision, shutdown, signals, and reaping |
| `knave-config` | Typed access to the canonical Knave configuration |
| `knave-desktop-api` | Private runtime desktop messages |
| `knave-wayland` | Wayland client and layer-shell integration |
| `knave-renderer` | wgpu device, surfaces, rendering, and frame scheduling |
| `knave-ui` | Renderer-independent UI primitives and state transitions |
| `knave-shell` | Desktop-facing shell composition and interaction |
| `villain` | Compositor, layout, focus, window management, and input policy |

Persistent configuration flows through Knave settings. Runtime state flows
through the session runtime directory or a typed service interface. Shell code
does not reach into Villain's private implementation, and Villain does not
write competing user-facing configuration.

The standalone `knave-ui` repository owns the `knave-ui` and `knave-renderer`
crates, assets and rendering tests. This repository consumes their published
crates and owns desktop composition, application integration and Wayland
hosting.


## Desktop IPC

The build produces one executable, `knave`. Session, Villain, Shell and
helpers use private `knave --internal …` modes. Polkit remains the
authorization boundary for privileged helpers.

`knave-desktop-api` is a private coordinated-build contract. Update senders
and receivers together. External clients use the
[CLI](cli.md) or standard [Wayland](wayland-protocols.md) and D-Bus interfaces.

Villain pushes complete snapshots on a dedicated subscription connection.
The first initializes Shell, and later frames replace prior state. Pending
updates can coalesce. Metadata changes advance the generation, while pointer
motion and pixel-only commits leave it unchanged. Shell reconnects with
backoff, rebuilds its state and invalidates previews even if a restarted
compositor reuses a generation. Commands and previews have separate
connections. See [performance](performance.md) for resource review.

## Portal backend

The separate XDG portal backend owns D-Bus requests, authorization, and
PipeWire streams. Villain provides capture protocols. Shell presents consent
and sharing controls via the coordinated private picker contract. Direct
sessions configure activation for the matching backend.

## Shell hosting and Overview

`knave-wayland` owns connections, seat input, surfaces and frame callbacks.
Shell applications own their scene state and actions. The host keeps input and
layout in logical coordinates and uses fractional buffer scaling when both
fractional-scale and viewporter are available.

Villain publishes both the owning output and the currently displaying output
for each workspace. The status bar and Overview use ownership to show their
output’s workspace list. Global workspace IDs still identify IPC targets.

Shell owns Overview hit testing and sends pane rectangles, workspace IDs and
corner radii to Villain. Villain validates geometry, applies it with the
Overview surface commit, and draws workspace textures below Shell controls.
Surface destruction clears pane and visibility state. Villain treats the largest
pane as selected and updates that workspace and its immediate neighbors live.
Other cards use cached thumbnail textures that refresh when their window layout
changes. Closing Overview releases its pane and preview textures.

## Desktop services

The session owns notifications and the Quick Settings service. Notification
delivery uses `org.freedesktop.Notifications` when Knave can acquire the
name. History and Do Not Disturb state live in the user's state directory.
The session reads durable notification images from the SQLite cache on
demand. The closed notification center requests active banners only.
Quick Settings owns device queries and reports measured changes to Shell.
Privileged charge-limit writes go through the Polkit-authorized helper.
