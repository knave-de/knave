# Window appearance

Knave validates `[compositor.appearance]`. Villain owns geometry, rendering,
and hit testing. Distances use logical pixels, opacity uses integer percentages,
and colors use straight `#RRGGBB` or `#RRGGBBAA`. Apply validated edits or
theme CSS changes with `knave reload`.

## Geometry

| Table | Independent fields | Default | Valid range |
| --- | --- | --- | --- |
| `gaps.outer` | `top`, `right`, `bottom`, `left` | 6 | 0–4096 |
| `gaps.inner` | `top`, `right`, `bottom`, `left` | 6 | 0–4096 |
| `border.width` | `top`, `right`, `bottom`, `left` | 2 | 0–128 |
| `border.radius` | `top_left`, `top_right`, `bottom_right`, `bottom_left` | 3 | 0–4096 |

Outer gaps inset the usable area after panel reservations. Each tile contributes
its inner gaps, so adjacent defaults add to 12 px. Floating windows use outer
gaps and retain saved geometry within the usable area. Borders reserve space
around both the client content and any compositor titlebar. A border click
focuses the window. Rounded cutouts and shadows receive no window input.

Opposing gaps shrink to retain at least one pixel of content. Oversized
adjacent radii scale together. Popups keep their own geometry.

## Layout state

The master ratio override is per workspace and survives reload. Reset drops
the override and restart discards runtime ratios. A divider drag owns a pointer
grab, and reload or a workspace/layout change cancels it. The grab leaves
keyboard focus with the current client.

Maximization uses the panel-excluding usable area and preserves tiled order or
floating geometry. Fullscreen takes precedence while retaining maximized state.
Villain owns logical workspace changes and focus. Workspace transitions use
render offsets and a cancellable frame-paced timer, with stationary bars and
cursor.

## Rendering and decorations

- Focus selects the `focused` or `unfocused` appearance and repaints even
  without a client commit. Explicit edge and shadow settings override theme
  values. Border and shadow alpha are independent of content opacity.
- Blur samples content lower in the stacking order and appears through
  transparency. It leaves client text, the cursor and upper Shell layers sharp.
- Tiled and floating effects are individually enabled by default. Maximized
  effects are individually opt-in, with outer gaps only. Fullscreen uses the
  entire output and bypasses effects. Overview uses the same appearance policy.
- Villain supplies server-side titlebars for negotiated Wayland SSD and eligible
  XWayland windows. Disabling `[compositor.titlebar].enabled` hides Villain's
  titlebar while retaining SSD negotiation for capable clients. Session
  `window_controls = "auto"` follows that policy for GTK buttons, while
  `"standard"` and `"none"` set them independently.

## Example

```toml
[compositor.appearance.gaps.outer]
top = 12
right = 16
bottom = 12
left = 16

[compositor.appearance.border.radius]
top_left = 12
top_right = 12
bottom_right = 8
bottom_left = 8

[compositor.appearance.unfocused]
opacity = 85
```
