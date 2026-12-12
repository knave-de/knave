# Output capture v1

Villain advertises the standard ext output capture source and image copy capture
v1 protocols. Sessions offer XRGB8888, ARGB8888 and ABGR8888 SHM frames
in that order. The first two use BGR byte order with an opaque filler or
alpha byte respectively. ABGR retains the native RGBA readback.
A timer exists only while
frames are pending; rendering includes workspace content, layer surfaces, overview
panes and optionally the cursor. Session and pending-frame counts are capped at
eight, frames at 8 Mi pixels. Mode changes renew buffer constraints; removed
outputs stop the session. Cursor-only capture sessions terminate as unsupported.
See Knave ADR 0005 for backend consent, resource ownership and verification.

Villain exposes Smithay's `zwlr_virtual_pointer_v1` manager. Client access is
controlled by `[compositor.input].allow_virtual_pointer` (enabled by default);
events enter the same pointer, focus, and compositor-action path as physical
pointer events. Disable it when clients must not synthesize pointer input.

Absolute virtual pointer coordinates span the logical desktop unless the
client selects a mapped output. In that case the coordinates span that
output alone, including its last pixel. Positions in gaps clamp to the
nearest output. Button presses focus the output under the pointer using
the same grab and exclusive-focus checks as physical pointer presses.
