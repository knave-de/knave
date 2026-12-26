# CLI contract

Knave owns the public command surface for the complete desktop environment.
Villain-local control commands are not a second interface.

## Environment CLI

The `knave` binary owns configuration and session operations:

| Command | Behavior |
| --- | --- |
| `knave version` | Print the Knave package version. |
| `knave session start` | Load the canonical configuration and supervise Villain and configured Shell roles. |
| `knave session check` | Run the same validation as `knave config check` and report its backend and component binaries. |
| `knave config path` | Print the resolved configuration path. |
| `knave config init` | Create a user override file, or a default configuration when `KNAVE_CONFIG` is set. Fail if the target already exists. |
| `knave config check` | Validate the configuration without writing it, including everything a compositor start or reload needs: shortcuts, theme, keyboard map and environment file. |
| `knave config print` | Print the preserved editable TOML document. |
| `knave update --check` | Print the installed and the newest published release of the installed channel. Exits 0 whether or not an update exists, non-zero only if it cannot find out. |
| `knave update` | Check, and if a newer release exists run the installer in the terminal, showing its output. A system install asks for authorization through `pkexec`. |

`knave update` works only for a Knave installed by `install.sh`, which writes
the record that names its channel and mode; see
[update checks](updates.md).

See the [configuration precedence](configuration.md#ownership-and-writes)
for the user path, system directories, and isolated `KNAVE_CONFIG` override.

## Plugins

Use `knave plugin` to install registry releases, manage grants and pairing,
and control managed plugins in the selected Wayland session. See the
[plugin guide](../../plugins/README.md) for commands and example clients.

## Desktop control CLI

Desktop-control invocations of `knave` send one request to the active desktop
and print the JSON response. `KNAVE_SOCKET` overrides socket discovery; when `WAYLAND_DISPLAY`
is absent, it discovers the socket if exactly one live Knave session is present.
If multiple sessions are live, set `WAYLAND_DISPLAY` or `KNAVE_SOCKET` to select one.

| Command | Request |
| --- | --- |
| `knave reload` | Reload compositor-owned settings. |
| `knave dispatch reload` | Explicit dispatch spelling for reloading compositor-owned settings. |
| `knave snapshot` | Print the complete desktop snapshot. |
| `knave windows` | List window summaries. |
| `knave workspaces` | List workspace summaries. |
| `knave desktop-version` | Query the running compositor package identity and version. |
| `knave devices` | List input devices with their enabled state, capabilities, and matched `[[compositor.device]]` rule index. |
| `knave keybinds` | Print active `modkey`, effective compositor bindings with custom/default flags, and registered global shortcuts. |
| `knave watch` | Stream replacement `DesktopSnapshot` objects as newline-delimited JSON. |
| `knave active-window` | Print the focused window, if any. |
| `knave active-workspace` | Print the active workspace. |
| `knave dispatch move-window [--target TARGET] [--window ID]` | Begin interactive movement/rearrangement; target selectors are mutually exclusive. |
| `knave dispatch resize-window [--target TARGET] [--window ID] [--edge EDGE]` | Begin floating resize or tiled master split adjustment. |
| `knave dispatch toggle-floating` | Toggle the focused window between tiled and floating. |
| `knave dispatch close` | Close the focused window. |
| `knave dispatch maximize` | Maximize the focused window within the usable workspace area. |
| `knave dispatch unmaximize` | Restore its underlying tiled/floating layout without changing fullscreen or minimization. |
| `knave dispatch toggle-maximize` | Toggle the focused window's saved maximization state. |
| `knave dispatch minimize` | Minimize the focused window. |
| `knave dispatch restore-minimized` | Restore the most recently minimized window. |
| `knave dispatch screenshot <region\|output\|window> <save\|clipboard>` | Capture a region, focused output or focused window. |
| `knave dispatch move-to-workspace <1-10>` | Move the focused window to a workspace. |
| `knave dispatch move-to-next-monitor` | Move the focused window to the next enabled monitor and follow focus. |
| `knave dispatch move-to-previous-monitor` | Move the focused window to the previous enabled monitor and follow focus. |
| `knave dispatch focus-next-monitor` | Focus the next enabled monitor and move the cursor onto it. |
| `knave dispatch focus-previous-monitor` | Focus the previous enabled monitor and move the cursor onto it. |
| `knave dispatch resize-master <delta>` | Adjust the master size by -80 to -1 or 1 to 80 percentage points (positive always grows the master). |
| `knave dispatch set-master-position <left\|right\|top\|bottom>` | Set the active workspace's master window position. |
| `knave dispatch cycle-master-position [next\|previous]` | Cycle the active workspace's master window position clockwise (or counter-clockwise). |
| `knave dispatch promote-master` | Swap the focused tiled window with master (or with the first stack window when master is focused). |
| `knave dispatch toggle-overview` | Toggle Overview. |
| `knave dispatch previous-workspace` | Visit the previous workspace. |
| `knave dispatch next-workspace` | Visit the next workspace. |
| `knave dispatch last-workspace` | Return to the last active workspace. |
| `knave dispatch reset-master` | Reset the active workspace's master ratio to the configured default. |
| `knave dispatch reset-layout` | Reset the active workspace's master ratio, master position, and stack weights to defaults. |
| `knave dispatch focus-next` | Cycle focus forward. |
| `knave dispatch focus-previous` | Cycle focus backward. |
| `knave dispatch focus-left` | Move focus left. |
| `knave dispatch focus-right` | Move focus right. |
| `knave dispatch focus-up` | Move focus up. |
| `knave dispatch focus-down` | Move focus down. |
| `knave dispatch move-left` | Move the focused window left. |
| `knave dispatch move-right` | Move the focused window right. |
| `knave dispatch move-up` | Move the focused window up. |
| `knave dispatch move-down` | Move the focused window down. |
| `knave dispatch workspace <1-10>` | Focus a workspace. |
| `knave dispatch focus-window <id>` | Focus a non-minimized window. |
| `knave dispatch restore-window <id>` | Restore and focus a window. |
| `knave dispatch exec <program> [args...]` | Spawn a compositor-managed process. |
| `knave dispatch quit` | Ask the compositor to shut down. |

In extended mode, explicit `workspace` and `move-to-workspace` arguments refer
to global IDs from `knave snapshot`. Workspace keybindings and relative
navigation use local workspace numbers on the keyboard-focused output.

Run `knave dispatch screenshot region clipboard` to select a region and copy
it. Use `output` for the focused display or `window` for the focused window.

The `dispatch reload` spelling remains accepted as an explicit dispatch form;
`knave reload` is the short form. Unknown commands, missing arguments, trailing arguments for fixed-arity commands,
invalid numeric IDs, and workspace IDs outside 1-10 return a non-zero exit status
and a usage diagnostic.

## Internal transport boundary

CLI commands and their documented output are the external control interface.
The Unix-socket requests, subscriptions, service messages, and `--internal`
process modes are private implementation details, updated together. The crate
name `knave-desktop-api` is internal and does not promise a public Rust/wire API.
Standard Wayland and D-Bus interfaces retain their external contracts.

Internal payload changes require consumer discovery, coordinated
updates in Knave, Villain, Shell, and portal components that use them, and tests
for the resulting package set.

Interactive commands resolve their target once (focused by default), acknowledge
startup immediately, and continue after the CLI disconnects. Move/resize use
pointer motion; left-button release or Enter commits and Escape cancels. Explicit
edges apply to floating windows and accept top, bottom, left, right, top-left,
top-right, bottom-left, bottom-right. Without an edge, resize selects the corner
nearest the initial pointer. Background, minimized, maximized/fullscreen targets
and competing grabs are rejected. There is no cancellation IPC command.

## Window metadata

`windows`, `active-window` and `snapshot` report the local client `pid` at
window creation (Wayland peer credentials or X11 XRes), or `null` if unknown.
A process may own several windows. Use the window ID for targeting.

Mapped windows report `geometry` as `{x, y, width, height}` in global logical
desktop pixels, excluding compositor decorations. Unmapped windows and windows
without a positive size report `null`. Mapping does not guarantee visibility
through overlapping windows. Query again after a layout change.
