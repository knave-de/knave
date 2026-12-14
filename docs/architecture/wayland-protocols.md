# Wayland protocols

## Output capture

Villain advertises the standard ext output capture source and image copy capture
v1 protocols. Sessions offer XRGB8888, ARGB8888 and ABGR8888 SHM frames
in that order. The first two use BGR byte order with an opaque filler or
alpha byte respectively. ABGR retains the native RGBA readback.
A timer exists only while
frames are pending; rendering includes workspace content, layer surfaces, overview
panes and optionally the cursor. Session and pending-frame counts are capped at
eight, frames at 8 Mi pixels. Mode changes renew buffer constraints; removed
outputs stop the session. Cursor-only capture sessions terminate as unsupported.
See [portal ownership](component-boundaries.md#portal-backend).

## Virtual pointer

Villain exposes Smithay's `zwlr_virtual_pointer_v1` manager. Client access is
controlled by `[compositor.input].allow_virtual_pointer` (enabled by default);
events enter the same pointer, focus, and compositor-action path as physical
pointer events. Disable it when clients must not synthesize pointer input.

Absolute virtual pointer coordinates span the logical desktop unless the
client selects a mapped output. In that case the coordinates span that
output alone, including its last pixel. Positions in gaps clamp to the
nearest output. Button presses focus the output under the pointer using
the same grab and exclusive-focus checks as physical pointer presses.

## Foreign toplevel management

Villain exposes version 2 of `zwlr_foreign_toplevel_manager_v1` to connected
Wayland clients. This grants clients access to managed window titles, app IDs,
state and output membership, and lets them request window actions including
close. Activation uses the local seat, restores minimized windows and selects
their workspace. Exclusive layer focus blocks activation. Fullscreen uses the
window's own output. Taskbar rectangle hints do not affect layout.

Each client can hold eight subscriptions. Stopping a manager ends discovery
but existing handles continue receiving changes until destroyed or closed.
The separate ext foreign-toplevel list remains the source for portal capture.
No configuration or private IPC migration is required.
