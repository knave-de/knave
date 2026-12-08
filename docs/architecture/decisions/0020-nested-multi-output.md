# Two outputs in the nested desktop

## Context

Villain used the Winit host window as a single Wayland output and could show one
workspace at a time. An isolated, repeatable multi-output setup is needed to
verify workspace behavior before changing the direct DRM/KMS backend.

## Decision

The desktop harness opts into a private Winit layout with two distinct Wayland
outputs in one host window. Villain retains one visible workspace per output and
one keyboard-focused workspace for the seat. Clicking an output focuses it.
Numbered shortcuts focus an already visible workspace on its output, or show a
hidden workspace on the focused output. Relative navigation skips the workspace
visible on the other output. Each output has its own layout and layer bounds.

The nested outputs share one host damage tracker, one frame callback clock and
one cursor. Workspace scenes are clipped to their output bounds and composed
onto the existing host framebuffer. Two-output switches are immediate. The
session supervises a bar and wallpaper for each test output, with the second
pair targeting the already announced secondary output. Both wallpaper children
apply the same session assignment and reload policy. Opening Overview selects
the keyboard-focused output and sizes the session-owned layer to that display.
Its background and live panes are composited within that output. Switching
keyboard focus to another output closes Overview. Screenshot region selection
freezes both outputs and maps the drag to a single rectangle in the host
framebuffer. Areas between outputs remain transparent in the resulting PNG.
This mode uses the common compositor scale and a fixed 60 Hz mode.

## Impact and verification

Villain owns output geometry, workspace visibility, input, rendering and capture
routing. The Knave harness enables the mode before starting the workspace
executable. Session starts the additional Shell roles only for explicit nested
test sessions. Each role owns one Wayland/WGPU host and terminates with the
session or on a supervised restart. The private desktop snapshot retains its
keyboard-focus meaning for the active flag. Workspace summaries name the
Wayland output displaying each visible workspace. Each bar matches that name
to the output its layer surface entered. Overview layout and panes use the
chosen output's logical coordinates. Deploy Villain and Shell together because
they share the desktop snapshot shape. No configuration or user-data migration
is required. Reverting the workspace highlight fix restores focus-based
highlights.

The existing event loop, scene cache bounds and Winit swapchain are reused.
The second output adds bounded scene work per redraw and may use an additional
scene texture in the existing cache. The nested smoke test checks Wayland
announcements, focus, both bars and wallpapers, live pixels on both sides, and
resource counts. The harness also opens Overview on each output and checks
that launching from the right-hand search opens the app on that workspace.
An ordinary harness run covers the default one-output path. See
[two direct DRM outputs](0021-direct-drm-two-outputs.md) for the TTY backend.
