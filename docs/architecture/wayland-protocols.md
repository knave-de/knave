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

## Security context (`wp_security_context_v1`)

Villain exposes `wp_security_context_v1` to trusted clients (at most 32 active
listener sockets per creator client). Clients connecting through a security
context listener keep standard windowing, rendering, input, dialog, foreign
parent, activation, toplevel-icon, and text-input protocols, while losing access
to privileged globals:

- `wp_security_context_manager_v1`
- `zwlr_data_control_manager_v1` and `ext_data_control_manager_v1`
- `zwp_virtual_keyboard_manager_v1` and `zwlr_virtual_pointer_manager_v1`
- `zwp_input_method_manager_v2`
- `zwlr_layer_shell_v1`
- `zwlr_foreign_toplevel_manager_v1` and `ext_foreign_toplevel_list_v1`
- `ext_output_image_capture_source_manager_v1`,
  `ext_foreign_toplevel_image_capture_source_manager_v1`,
  `ext_image_copy_capture_manager_v1`, and `knave_workspace_capture_manager_v1`
- `zwlr_output_manager_v1`, `zwlr_output_power_manager_v1`, and
  `zwlr_gamma_control_manager_v1`
- `ext_workspace_manager_v1`
- `ext_session_lock_manager_v1`

## Input methods (`zwp_text_input_v3` and `zwp_input_method_v2`)

Villain exposes `zwp_text_input_manager_v3` to all clients and
`zwp_input_method_manager_v2` to unsandboxed clients. Focus transitions follow
keyboard focus via Smithay's seat integration, and IME candidate popups render
relative to the focused window or layer surface. Keys forwarded by an IME
client's own virtual keyboard bypass the active IME keyboard grab to prevent
forwarding loops with daemons such as Fcitx5 or IBus.

## Dialogs, cross-client parents, activation, and icons

- **`xdg-dialog-v1`**: Toplevels marked `Modal` float and center over their
  parent (or output) instead of tiling; calling `unset_modal` or destroying the
  dialog object restores tiling eligibility unless a parent or fixed size
  requires floating. Parentless non-modal `Dialog` hints remain tiled because
  GTK 4 attaches `xdg_dialog_v1` to ordinary windows.
- **`xdg-foreign` v2 (`zxdg_exporter_v2` / `zxdg_importer_v2`)**: Imported
  parents feed the existing `parent_changed` / `refresh_window_hints` path so
  portal dialogs (such as `knave-files` FileChooser) attach to their caller.
- **`xdg-activation-v1`**: Tokens expire after 10 seconds and require either a
  seat serial or an origin surface. Activation is ignored while the session is
  locked or an exclusive layer surface holds focus.
- **`xdg-toplevel-icon-v1`**: Client-provided icon names and pixel buffers are
  accepted into Smithay's `ToplevelIconCachedState`.

## Explicit sync (`wp_linux_drm_syncobj_v1`)

On the DRM/TTY backend, Villain advertises `wp_linux_drm_syncobj_manager_v1`
only when `supports_syncobj_eventfd` returns `true` for the opened DRM device.
When a commit carries an explicit acquire point, Villain skips its implicit
DMA-BUF pre-commit blocker so explicit timeline fences govern readiness.

## Output management, power, and gamma

All three wlroots output protocols are restricted to unsandboxed clients and
apply **in memory only**. None of them modifies `~/.config/knave/config.toml`;
`knave reload` or a restart restores the configured state.

- **`zwlr_output_management_v1` (v4)**: Publishes active outputs, modes, scale,
  transform, position, enabled state, and adaptive-sync state. Supports `test`
  and `apply` with serial checking, rejects disabling every output, and caps
  each client at 8 managers. Custom modes that do not match an advertised DRM
  mode fail cleanly.
- **`zwlr_output_power_management_v1`**: Tracks runtime DPMS `On`/`Off` per
  output (up to 32 handles per client). On TTY, powered-off outputs clear
  scanout and skip rendering without affecting lid-close or idle-lock state.
- **`zwlr_gamma_control_manager_v1`**: Grants exclusive per-output CRTC gamma
  ramp control on TTY (bounded to 65,536 entries per channel, exact byte-length
  validation) and restores the previous or linear ramp on destruction. While
  external gamma control is active on an output, Villain bypasses its built-in
  Night Light shader on that output. On outputs without hardware gamma LUTs
  (such as nested Winit), requests emit `failed`.

## Workspaces (`ext_workspace_v1`)

Villain exposes `ext_workspace_manager_v1` (version 1, up to 8 managers per
client, unsandboxed clients only). Each output maps to a workspace group;
assigned workspaces advertise stable IDs (`ws-N`), numeric names, zero-based
coordinates, `Active`/`Hidden` state, and the `Activate` capability. Pending
activation takes effect on `commit` unless the session is locked or an
exclusive layer surface holds focus.

## Game Mode and frame-pacing protocols

Villain exposes all four Smithay frame-pacing and content protocols to every
client (including sandboxed Flatpak games):

- **`wp_fifo_v1`**: Surfaces committing FIFO wait barriers are drained on the
  frame clock tick for visible windows and flushed immediately for hidden,
  minimized, or unmapped surfaces (or when `[compositor.game_mode].frame_pacing`
  is `false`) so clients cannot deadlock.
- **`wp_commit_timing_v1`**: Surfaces with queued presentation timestamps are
  drained against `CLOCK_MONOTONIC` on the frame clock and flushed immediately
  when hidden or when `frame_pacing` is `false`.
- **`wp_content_type_v1`**: Fullscreen windows declaring `game` activate Game
  Mode automatically when `[compositor.game_mode].mode = "auto"` (the default),
  enabling automatic VRR when `auto_vrr = true`.
- **`wp_alpha_modifier_v1`**: Surface-tree alpha scaling applied directly by
  Smithay's `WaylandSurfaceRenderElement`.

Runtime control is exposed via `knave dispatch set-game-mode <on|off|auto>` and
`knave dispatch toggle-game-mode`.

## Tearing control (`wp_tearing_control_v1`)

Villain advertises `wp_tearing_control_manager_v1` (version 1) to all clients
and stores each surface's double-buffered `PresentationHint` (`vsync`/`async`),
raising `tearing_control_exists` on duplicate attachments and reverting to
`vsync` on destroy. Tearing policy checks `[compositor.game_mode].allow_tearing`,
Game Mode activation, and fullscreen `async` hints. Because pinned Smithay
`7ff0ede`'s `GbmBufferedSurface` does not expose `DRM_MODE_PAGE_FLIP_ASYNC`,
actual hardware async flips remain disabled (`backend_supports_async_flip = false`)
and are never faked.

## Color management and HDR (`wp_color_management_v1`)

Villain advertises `wp_color_manager_v1` (version 1) to all clients with:

- Features: `icc_v2_v4`, `parametric`, `set_primaries`, `set_tf_power`,
  `set_luminances`, `set_mastering_display_primaries`,
  `extended_target_volume`, and `windows_scrgb`.
- Named transfer functions: `srgb`, `ext_srgb`, `gamma22`, `gamma28`, `bt1886`,
  `ext_linear`, `st2084_pq`, and `hlg`.
- Named primaries: `srgb`, `bt2020`, `display_p3`, `dci_p3`, and `adobe_rgb`.
- ICC v2/v4 validation: bounded reads (8 MiB), `acsp` signature, RGB class
  checks, `cICP` tag decoding, and matrix-TRC primaries extraction. Invalid or
  unsupported ICC profiles emit `wp_image_description_v1.failed`.

Rendering runs through Villain's GLES color pipeline (`color_pipeline.rs` +
`color_manage.glsl`) using an FP16 (`Abgr16161616f`) intermediate buffer when
supported (falling back cleanly to `Abgr8888`), CIE 1931 + Bradford D65 gamut
conversion matrices, luminance anchoring to `sdr_brightness` (default 203 nits),
and extended Reinhard tone mapping. Standard SDR sRGB outputs with SDR sRGB
surfaces skip the intermediate pass completely.

On DRM/TTY, `[[compositor.output.display]]` `hdr = true` checks both the
connector's EDID (CTA-861 HDR Static Metadata Data Block with the SMPTE
ST 2084 PQ bit) and its `HDR_OUTPUT_METADATA` / `Colorspace` (`BT2020_RGB`) /
`max bpc` properties before publishing CTA-861.3 Type 1 HDR10 static metadata
blobs. SDR-only panels keep SDR rendering cleanly even when the driver exposes
the HDR properties. SDR properties are restored and blob handles destroyed on
disable, reload, or shutdown. Real HDR10 monitor output remains pending
hardware verification.

## Intentionally unadvertised / pending items

- **Direct scanout and overlay planes**: Reserved for a dedicated DRM change
  with ON-vs-OFF hardware benchmarks.
- **DRM async page flips (`DRM_MODE_PAGE_FLIP_ASYNC`)**: Waiting on Smithay
  backend support before `wp_tearing_control_v1` hints flip asynchronously.
