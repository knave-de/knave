# Configuration

The canonical user configuration is:

    ~/.config/knave/config.toml

`knave-config` is the typed API for reading and modifying that file. It is
not a second persistence system. Every setting has a schema, validation rules,
and an explicit default.

The top-level sections are owned by Knave:

- [compositor] is the typed projection consumed by Villain.
- [session] controls environment startup and process supervision.
- [shell] controls which Knave shell surfaces are started.

The session fields are:

- backend: auto, tty, or winit;
- restart_on_failure: whether bounded component restart is enabled;
- window_controls: `auto` (default), `standard`, or `none`, controlling the
  session's GTK/GSettings window action buttons policy (`button-layout` and
  `gtk-decoration-layout`); and
- `[[session.startup]]` entries: optional commands launched after the shell
  roles have been started.

Each startup entry has a `command` array whose first string is the executable
and remaining strings are its arguments. Knave does not run a shell or expand
variables and globs. To use shell syntax, configure an explicit shell such as
`command = ["sh", "-lc", "command"]`. Up to 64 commands may be configured;
an empty executable or NUL character is invalid. Startup commands inherit the
session environment and receive its `WAYLAND_DISPLAY`; inherited `DISPLAY` and
`WAYLAND_SOCKET` values are cleared so nested sessions cannot target the host
desktop. Once Villain reports its XWayland display, Knave also sets `DISPLAY`
for startup commands, so X11 applications such as `xterm` can use the session's
XWayland server.

`start_bar` starts the persistent bar role. `start_overview_service` starts one
session-owned Overview process, hidden until toggled by Villain; it defaults to
true. Setting it false disables Overview for that session. These settings are
consumed by the Knave session supervisor and are not a second shell config file.

Villain and the shell receive typed projections from Knave. They do not create
competing user-facing configuration files.

The volume and brightness keys adjust levels by five percentage points.
Speaker and microphone mute keys toggle independently. The default bindings
use `gdbus` to call the session Quick Settings service's private `Adjust`
method. It uses `wpctl` and `brightnessctl` and reports the measured value in
a temporary banner when notifications are enabled. Brightness stops at 1%.
Override the corresponding XF86 keys with `[[compositor.bind]]` as usual.

Each `[[compositor.bind]]` entry overrides the default binding with the same key
combination; unmentioned defaults stay active, and entries that match no default
are additions. Omitting the list uses Villain's defaults. Overriding
`keys = "MOD"` replaces the default modifier-release Overview toggle. Settings
writes preserve custom bindings.

Install `playerctl` to control MPRIS players with the unmodified playback keys.
`XF86AudioPlay` toggles playback. `XF86AudioPause`, `XF86AudioStop`,
`XF86AudioNext` and `XF86AudioPrev` pause, stop or change tracks.
Override individual keys with ordinary `[[compositor.bind]]` entries.

## Idle locking

`[compositor] locked_power_off_seconds` sets the physical inactivity delay after locking before direct DRM outputs turn off. The default is 60 seconds, the maximum is 86400, and zero disables power-off. Keyboard or pointer input wakes the locker.

`[compositor] idle_lock_seconds` accepts an integer from 0 through 86400.
The default is 600 seconds. Zero disables automatic locking. Run `knave reload`
to apply changes. A visible surface that inhibits idle prevents automatic
locking. Manual locking and suspend protection remain available. The
`lock` binding action takes no arguments and defaults to Ctrl+Alt+L.
See [session locking](decisions/0022-session-lock.md).

## Output scaling

`[compositor] scale` sets the global logical-to-buffer scale from 1.0 through
4.0, defaulting to 1.0. Villain rounds the value to the nearest 1/120th for
Wayland fractional-scale negotiation. `knave reload` applies the new scale to
the current output and sends updated preferred scales to connected clients. The
shell renders scaled buffers while keeping layout and pointer coordinates in
logical pixels. Clients without fractional-scale and viewporter support keep
using the integer `wl_output.scale` fallback. Per-output scale selection is not
part of this setting.

Configuration changes must:

1. parse and validate before writing;
2. write through a temporary file and atomically replace the target;
3. preserve user-defined values, bindings, and unknown fields when the
   preservation policy permits them.

The project is unreleased and uses one current configuration format without a
schema version or migrations. Compositor settings belong under `[compositor]`;
root-level compositor keys are not interpreted. `start_overview_service = false`
always disables Overview. See [the decision](decisions/0010-unversioned-configuration.md).

## Master/stack width

The configuration accepts the additive `[compositor] master_percent` setting: an integer
from 10 through 90, default 50. The master receives this percentage of usable
workspace width, excluding reserved panels; the stack receives the remainder.
One tiled window still fills the usable area. Villain owns layout and input;
Knave only validates, preserves and writes the setting. Unknown TOML entries
remain preserved.

Villain's matching `feat/layout-split-resize` change consumes this projection.
The session and Shell behavior and desktop message shapes are unchanged.
Rebuilding Rust consumers that use complete
`CompositorConfig` literals requires initializing the new field. Deploy this
Knave configuration library before the matching Villain dependency pin.

Dragging the master/stack divider or using `resize-master` creates a workspace
session override; it never writes configuration. Reload updates workspaces
without overrides. `reset-master` clears the active override and uses the latest
configured default. Restart discards all overrides. To roll back, restore the
previous Villain binary and remove `resize-master`/`reset-master` entries from
custom bindings; the new percentage key may remain for a later upgrade.

## Focus switching

The additive `[compositor] focus_cycle_order` setting selects the order
`focus-next`/`focus-previous` shortcuts walk a workspace's windows: `layout`
(master, then stack top to bottom) or `mru` (most recently focused first).
Default `layout`; both directions wrap. The
`[compositor.input]` table gains `focus_follows_mouse` (default true): when
true, moving the pointer onto a window switches keyboard focus; when false,
window focus changes on click only. Both keys are consumed by Villain's
`feat/focus-switching` change; consumers using complete `CompositorConfig`
literals need the new fields, and the Knave configuration library must deploy
before the matching Villain dependency pin.

## Window rules

`[compositor.window_rules]` configures initial placement for new windows. The
optional `apply = "on_open"` is the default. `[[compositor.window_rules.application]]`
entries match an exact Wayland `app_id`; `[[compositor.window_rules.rule]]`
entries match specific windows by any combination of exact `app_id`,
`title_contains`, and Rust-regex `title_regex`. Conditions within one rule are
ANDed. Application preferences apply first, then matching specific rules in
file order; later values override only fields they set. Supported actions are
`placement = "tiled" | "floating"`, `center`, `stay_on_top`, and
`workspace = 1..10`, limited to the configured `[compositor.workspace].predefined`
range. A rule cannot target a dynamic workspace; increase `predefined` to retain
the target slot. Centering implies floating when requested. Rules run once when
a window first opens, so later manual moves are respected. Invalid regexes,
empty matchers, and out-of-range or unretained workspace targets reject the full
config and leave the active configuration unchanged. The compositor compiles
regexes on config load.

Window rules control placement and workspace only. Villain supplies a separate titlebar when `[compositor.titlebar] enabled = true` (default) and Wayland decoration negotiation or XWayland hints call for one; setting `[compositor.titlebar] enabled = false` disables server-side titlebars live on `knave reload` while continuing to negotiate `ServerSide` mode with SSD-capable `xdg-decoration` clients so they remain borderless instead of drawing fallback client-side titlebars. When `[session] window_controls = "auto"` (default), disabling titlebars also updates the session's GTK/GSettings button layout to `:` (none), while `window_controls = "standard"` or `"none"` decouples GTK window action buttons independently. See [the titlebar decision](decisions/0018-server-side-titlebars.md) and [the window-control policy](decisions/0019-session-window-controls-policy.md).

The configuration is typed by `knave-config` and consumed directly by Villain;
Settings can read and write these same fields without a second persistence
format. The first release supports numbered workspace slots only.

`[compositor] switch_to_new_window_workspace` defaults to `true`. When a new
window's initial placement selects an inactive workspace, Villain switches to
that workspace and focuses the window. Set it to `false` to keep the current
workspace active when windows open elsewhere. This applies to the final
workspace selected by window rules.

## Input devices

The optional `[compositor.keyboard]` table accepts XKB `layout`, `variant`
and `options` strings. Empty fields use system defaults. To switch between
US and German with Alt+Shift, set `layout = "us,de"`, `variant = ",nodeadkeys"`
and `options = "grp:alt_shift_toggle"`. List up to four layouts. Empty
variant positions select the corresponding layout's default variant.
`repeat_delay_ms` defaults to 200 (0–5000 ms) and `repeat_rate` defaults to
25 (0–200 keys per second). Zero rate disables repeat for compliant clients.

Run `knave reload` to apply changes. A keymap compilation failure keeps the
previous keyboard on reload and uses the system keyboard at startup.
Remove the table and reload to restore defaults. No migration is needed.

The additive `[compositor.input]` table sets the global touchpad policy:
`tap_to_click`, `natural_scroll`, `focus_follows_mouse`, and
`allow_virtual_keyboard` and `allow_virtual_pointer`, both defaulting to true.
Set `allow_virtual_keyboard = false` to prevent Wayland clients from binding
the virtual-keyboard protocol, or `allow_virtual_pointer = false` to prevent
clients from creating compositor-routed virtual pointer devices.
Per-device overrides use one or more `[[compositor.device]]` rules:

```toml
[compositor.input]
tap_to_click = true
natural_scroll = true
focus_follows_mouse = true
allow_virtual_keyboard = true
allow_virtual_pointer = true

[[compositor.device]]
name = "Example Touchpad"
tap_to_click = true
natural_scroll = false
sensitivity = 0.4
disable_while_typing = true

[[compositor.device]]
name = "*Receiver Mouse"
enabled = false
```

`name` is matched case-insensitively against the runtime device name and
supports the `*` and `?` wildcards. Every field except `name` is optional: an
unset field leaves the underlying libinput value untouched, so a rule that only
sets `sensitivity` never re-enables or re-configures tap-to-click. When several
rules match one device they apply in file order and later rules win. The global
`[compositor.input]` values apply first, then matching device rules override
them.

The supported fields are:

- `enabled`: when false, libinput stops delivering events from the device
  without detaching it; true restores them;
- `tap_to_click`, `tap_and_drag`, and `drag_lock`: touchpad tap behavior;
- `natural_scroll`: per-device scroll direction;
- `disable_while_typing`: disable the device while an internal keyboard types;
- `middle_emulation` and `left_handed`: button behavior;
- `sensitivity`: pointer acceleration speed in -1.0..=1.0, where 0.0 is the
  device default;
- `accel_profile`: `adaptive` or `flat`;
- `scroll_method`: `no_scroll`, `two_finger`, `edge`, or `on_button_down`;
- `scroll_button`: the button code used by `on_button_down`;
- `click_method`: `button_areas` or `clickfinger`.

Villain applies these rules when a device is added and re-applies them on
`knave reload`, so editing a rule and reloading enables, disables, or
re-tunes the device in the running session. `knave devices` lists the detected devices, whether each is currently
enabled, its libinput capabilities, and which rule index matched.
Device names are not written to configuration; use `knave devices` to
discover the exact name of the hardware you want to match. Writes are typed, so
unknown keys inside a rewritten `[[compositor.device]]` rule are dropped when
settings writes persist the projection, matching the existing
`[[compositor.bind]]` behavior; unknown keys elsewhere are preserved.

## Window appearance

The `[compositor.appearance]` settings configure window gaps, borders, corner
radii, focus appearance, side shadows and background blur. Gap contributions
default to 6 px per side; the two inner contributions form a 12 px intertile
gap, and inner plus outer contributions form a 12 px tiled perimeter. Borders
default to 2 px and corners to 3 px. Omitted focus colors and focused shadows
follow the selected desktop theme. See the
[complete contract and example](window-appearance.md). Maximization disables
effects by default, and fullscreen always bypasses them. The private desktop
API shape is unchanged.

## Wallpaper

```toml
[shell.wallpaper]
image = "/absolute/path/to/wallpaper.png"
fit = "cover"
```

`cover` fills the screen with a centered crop; `contain` shows the full image
with black bars; `stretch` fills the screen and may distort it. PNG is supported;
convert other formats first. Omit `image` to use the active theme's default
wallpaper, chosen from the appearance mode, contrast and chroma; with no
installed default the desktop stays black. Wallpaper changes — a new assignment, a cleared one, and image or fit changes — apply
on `knave reload` without a session restart; the session spawns or stops
the wallpaper process as part of the assignment. Appearance changes swap the
theme default the same way. See
[ownership and limits](decisions/0008-static-wallpaper.md).

## Overview dock

```toml
[shell]
pinned_apps = ["org.gnome.Nautilus.desktop", "firefox.desktop"]
```

`pinned_apps` is an ordered list of installed freedesktop desktop-file IDs. The
Overview dock shows active-workspace apps on the left and these pins, in order,
on the right of a divider. Clicking a running app focuses or restores one of its windows;
clicking a pinned app without a window launches it. `knave dispatch reload` refreshes
the running Overview dock after the configuration has been validated.

## Status bar

```toml
[shell.bar]
position = "top" # top or bottom
height = 36 # 24..=64 logical px
outputs = "all" # all or primary
autohide = false
left = ["launcher", "workspaces", "window_title"]
center = ["clock"]
right = ["tray", "notifications", "system"]

[shell.bar.clock]
format = "auto" # auto, short_24, short_12, date_time_24, or date_time_12

[shell.bar.workspaces]
show = "all" # all, occupied, or active_only

[shell.bar.tray]
max_visible = 32 # 0..=32

[shell.bar.system]
items = ["network", "volume"] # network, volume, battery, bluetooth, microphone, brightness
```

Standalone `[shell.bar]` modules also include `"battery"`, `"bluetooth"`,
`"microphone"`, `"brightness"`, and `"power"`. Each module ID may appear at most
once across `left`, `center`, and `right` (up to 24 total modules). Both the
persistent bar surface and the embedded Overview bar reload `[shell.bar]` live
on configuration edits and `knave reload`.

The primary output is the first in compositor layout order. Autohide leaves
a two-pixel strip at the selected edge. Moving the pointer there reveals the
bar over the workspace without reserving space. Overview keeps its embedded
bar visible. Standalone status and power buttons open Quick Settings.

## Desktop theme

```toml
[appearance.theme]
theme = "knave"
mode = "system" # system, dark, or light
```

Knave UI applications using the standard host and the Knave Shell load CSS from
`$XDG_DATA_HOME/knave/themes/<theme>/<mode>.css`; when `XDG_DATA_HOME` is
unset or relative it defaults to `~/.local/share`. Theme names contain only
ASCII letters, digits, `_` and `-`. `system` follows `[portal] color_scheme`
when it is 1 (dark) or 2 (light), and defaults to dark when it is 0. The
bundled Knave palette remains the base, desktop CSS overrides it, and app CSS
follows it. Missing CSS uses the bundled palette. Shell surfaces reload CSS
changes live, including atomic file replacements. Villain resolves compositor
border and shadow tokens when configuration loads; run `knavectl reload` after
editing a theme CSS file. Invalid updates retain the last valid appearance and
report an error.

Only the `[appearance.theme]` table form is supported. A scalar theme value
under `[appearance]` is invalid. The portal publishes the selected mode as
`color-scheme` (0/1/2) and uses `[portal] color_scheme` when `mode` is
`system`.

## Workspace gestures

`[compositor.gesture]` contains optional `[[compositor.gesture.bind]]` entries
with `fingers` (integer >= 1). The default three-finger bindings pair
`direction = "horizontal"` with `action = "workspace"` and
`direction = "vertical"` with `action = "overview"`. Up opens Overview and
down closes it. Either direction also accepts `action = "none"`. Other
pairings are invalid. Later entries override the same finger count and
direction. Villain reserves the entire stream when either direction is
enabled for that finger count. Disable both to forward it to applications.
Unknown source fields survive settings writes; unknown enum values reject the
configuration. A successful reload cancels any active swipe before replacing
bindings; failed validation leaves the running configuration intact.
These are Villain actions, not knave commands. See the
[gesture decision](decisions/0010-workspace-swipes.md).

## Workspace cycling

```toml
[compositor.workspace]
predefined = 1
skip_empty = true
```

`predefined` defaults to 1 and must be positive. Those numbered workspaces are
permanent. Villain keeps at least one dynamic slot after the predefined prefix
and one empty slot after the highest occupied workspace. Dynamic slots grow
when selected and are trimmed only from the end; gaps stay in place. Forward
navigation grows at the end and does not wrap, while backward navigation stops
at workspace 1. The optional `skip_empty` boolean defaults to false. When
enabled, next/previous shortcuts and workspace swipes scan for occupied
workspaces first, including minimized windows. If forward navigation finds no
occupied workspace ahead, it selects the next blank slot. Explicit workspace
selection still reaches empty slots. Reload changes both settings atomically;
invalid values retain the running configuration.

Swipe previews keep their target for the current travel direction. New windows
in an intervening slot do not change an in-progress preview. Reversal selects a
new target in the other direction. If the previewed workspace becomes empty,
the gesture is cancelled and its remaining events are consumed.
See [the decision](decisions/0011-skip-empty-workspaces.md).

Session components always use the running `knave` executable. Component binary
paths are not configuration settings. Unknown source data remains preserved by
settings writes; it cannot select a different component build.

## Concurrent settings saves

Knave settings writers lock the target directory for up to 250 ms while
waiting to begin a save. They reread the file under the lock and retain
changes to other top-level sections. If the same section has diverged,
reload before retrying. Editors outside Knave need to honor the advisory
lock to participate. The lock is released when the file handle closes.
No lock file or configuration migration is required.

## Login recovery

After starting the desktop, the session saves a private copy of the accepted
TOML under `$XDG_STATE_HOME/knave/last-good-*.toml` (normally in
`~/.local/state/knave`), keyed by configuration path. This copy can include
sensitive settings. If the TOML cannot be parsed or fails typed validation,
startup readers use that copy or built-in defaults and skip saved autostart
commands. The notification service reports recovery when enabled.

Run `knave config check` to diagnose the original file. Repair it and run
`knave reload` for live settings. Log in again for session settings and
to replace the recovery copy. Editors and reloads still reject invalid files.
A missing file selects defaults. Read permission errors and errors specific
to runtime resources are outside this fallback. Older builds ignore the copy.

## Automatic reload

The session Quick Settings service watches the parent of the configuration
file and the parent of its resolved symlink target. After 250 ms without
another write it requests the same reload as `knave reload`. Temporary
removal leaves the current settings active. Invalid changes keep the previous
desktop settings and request a notification. Session-only settings still
require another login. Changes made while locked require a reload after
unlocking. Nested sessions without a bar or Overview can use manual reload.

The service owns one filesystem watcher and a single pending wakeup.
Stopping the service releases both. No file format changes are needed.
Roll back the executable to restore manual-only reload.
