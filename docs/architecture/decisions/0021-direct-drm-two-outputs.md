# Two direct DRM outputs

## Context

The nested test backend supports independent workspaces on two outputs.
Villain's direct TTY backend previously configured one DRM connector.

## Decision

Villain configures up to two startup-connected connectors on the selected DRM
device. It places them left to right in connector order. They initially show
workspaces 1 and 2 and use the same focus, workspace navigation, and layer rules
as the nested desktop. The layout uses the common configured scale.

Each output owns its KMS surface, buffers, damage tracker, and in-flight flip.
The shared event loop completes flips by CRTC and resets both surfaces on VT
handoff. A second output whose buffers cannot be allocated leaves the first
output usable. Connector hotplug, layouts set by the user, and multiple DRM
devices are outside this slice.

Session queries the existing workspace snapshot before starting Shell children
and supervises the configured bar and wallpaper on each detected output. The
two wallpaper surfaces use the existing assignment and reload policy. This
adds one bounded startup query and at most one bar and wallpaper process.

Quick Settings and the notification center open on the output of the bar
that requested them. The bar's existing command worker sends Villain a
private placement request before toggling the panel. Each panel keeps its
existing process and surface. Notification banners use the primary output.

## Rollout and verification

Build and roll back Villain, Session, Shell, and the Wayland host together as
part of the Knave executable. The placement request is additive, and rollback
needs no user-data migration.

Verify the nested harness and an isolated KVM guest with one VirtIO DRM output
and then two. Check connector and Wayland geometry, workspace switching and
scanout contents, both shell layers, VT recovery, scale reload, and shutdown.
GPU-specific behavior requires a hardware run.
