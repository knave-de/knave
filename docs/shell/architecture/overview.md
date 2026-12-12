# Workspace overview

`knave-shell::overview::Overview` owns the retained UI and its input state. Knave
Session starts and supervises exactly one Overview process for the Wayland
session. It remains alive while hidden and maps its exclusive full-output layer
surface only when Villain publishes `overview_visible=true`. Villain owns
workspace/window state and composes application surfaces into at most three
overview rectangles.
The shell does not configure, resize, focus, or deliver input to those preview
surfaces. Its search, card, and minimized-window controls still dispatch normal
desktop actions. Workspace navigation keeps Overview open; entering the center
card, restoring a window, and launching an app wait for acknowledgement before
hiding. Escape hides it;
Super toggles the same session-owned instance. Hiding clears the query, focused
control, browsing/pages, pointer gestures, errors, and any launch waiting on the
catalog. Reopening selects the current active workspace. The catalog, icon
cache, loader, desktop snapshot, and in-flight action bookkeeping remain owned
by the service; ordinary visible snapshot updates preserve the current search.
Switching workspaces keeps the search field focused and its query intact, so
typing continues; only hiding or disconnecting dismisses the search.
Disconnection also resets the view. This is private Shell behavior with no
protocol or configuration change.

The shell computes one selected card and up to two neighboring cards from the
current logical output size and the active workspace in each desktop snapshot.
Arrows, side cards, dots, and bar chips dispatch `FocusWorkspace` without hiding;
the subscription updates the selected card, minimized icon tray, and projected bar
together. A failed switch leaves the last confirmed workspace selected. The
existing single in-flight action bounds repeated navigation requests. No new
worker, timer, or subscription is added. It sends their interior rectangles and workspace
IDs using `set_overview_panes`. Pane contents cover the full rounded card;
minimized controls, when present, render above them. Browsing and resizing replace the entire set; search clears it.
Villain also clears it when the overview layer surface unmaps or is destroyed.
Search lists installed applications, not windows. `knave-apps` reads XDG
`.desktop` entries; entries with `NoDisplay`, `Hidden`, `Terminal=true`, or unmet
`TryExec`/`OnlyShowIn` are skipped. Launching sends the existing `Spawn { argv }`
desktop command, so Villain starts the process with the session environment and
the overview hides only after it acknowledges.
`NoDisplay` entries remain out of search but their icon metadata is retained in
the same bounded catalog for matching running-window identities. `Hidden=true`
entries remain excluded and mask lower-priority desktop files.

The bottom dock shows distinct running apps from the active workspace on the
left, then a divider and configured `shell.pinned_apps` in order on the right.
A running pinned app appears once in the pinned section. Its icon shows a
running mark and a window count when applicable; clicking it focuses a visible
window or restores a minimized one. A pin without a window launches through the
same desktop command as search. Pins render while the app catalog loads, then
use catalog names and icons when available. The catalog loads off the input and
frame paths. The dock pages when its contents exceed the output width. It has no
all-applications control; app search remains the route to the full catalog.

Rows show each application's `Icon`, resolved by `knave-icons` with the icon theme
spec's size rule. Knave has no icon-theme setting and the shell reads no other
desktop's settings, so lookup tries `hicolor`, then every other installed theme by
name, then `pixmaps`.

Catalog and icon loading run on one worker owned by the `Overview`, started
when Overview first opens or needs the catalog. The input and frame paths never
read the filesystem. The job queue holds 32 jobs; icon requests are limited to
visible rows and tray pages and deduplicated, and finished icons live in a
128-entry cache. The worker wakes the host through `Application::set_waker`, and
`needs_frame` reports delivered results, so there is no polling. A scan examines
at most 16,384 directory entries and keeps at most 4,096 applications; reaching
a limit marks the catalog incomplete and logs it. The application limit counts
both launcher entries and retained running-window icon records. Only regular files are opened,
so a FIFO cannot block the worker.

After the first catalog request, a native filesystem watcher monitors XDG
application directories and their ancestors. Directory watches are nonrecursive;
subdirectories use the catalog's depth and entry bounds. Ancestor events are
filtered to application paths, so missing or replaced directories can recover
without watching unrelated subtrees. Read/access events are ignored. Changes
rescan on the existing loader after 150 ms of quiet, capped at one second per
burst. Search and All Applications share the replacement catalog; the query is
preserved, pagination resets, and app-row focus clears because indexes may have
changed. The previous catalog remains usable during loading or a failed refresh.
Only the newest undelivered catalog is retained, including while hidden. The
watcher adds one native notification thread and no idle polling timer. Dropping
the loader signals its worker, which releases watches after its current job;
a blocked filesystem job is detached rather than blocking shutdown.

Enter pressed before the catalog arrives launches the top result when it does. Minimized tray icons resolve a window's `app_id` to a
desktop entry icon; unmatched or unavailable applications reuse the generic
executable icon, and every tray entry stays a button that names its exact
window.
Icons rasterize at 64px (SVG through resvg without text or system fonts, PNG
downscaled if oversized).
Window and wallpaper textures are composed: there is no screenshot readback, PNG
transport, decoded image cache, or window input remapping in this path.

One bounded pane worker keeps IPC off the Wayland frame callback. It has a
single outstanding layout and reuses its connection until one second of
inactivity. On acknowledgement the host compares the complete pane list with
the latest scene. If they differ, it stages the newest layout before presenting.
Identical layouts need no new request. Transient connection
or unavailable errors retry with capped backoff; permanent API errors surface
to the UI. Desktop actions use a separate bounded worker. The snapshot subscription remains event driven;
failed connections use capped retry backoff. The non-application overview host
still uses its preview worker.

This needs matching Knave, Villain, and Shell packages that support visibility
and live panes. No persistent visibility configuration changes. Direct TTY,
nested GPU composition, focus restoration, and installed binaries require
live smoke verification; a Rust build alone cannot establish them.

The `--supports-overview-service` capability probe exits successfully without
a Wayland connection. Knave Session bounds it to two seconds and checks support
before launching the service. On desktop disconnection,
Overview unmaps locally and keeps its process for reconnection. Pending
activation completions do not queue a hide for an already-hidden surface,
and the host processes requests while hidden.

The pane worker acknowledges the staged layout before the host submits its
matching UI buffer. Villain activates the layout on that surface commit, and
backdrop visibility follows mapping. Layout can be registered before the first
buffer; normal opening no longer triggers the unavailable-response backoff.
The one-slot request and acknowledgement channels coalesce work and wake the host;
no polling or additional thread is introduced. Matching Shell and Villain builds
are required; the request payload is unchanged. Rollback restores both binaries.


Hovering a window in the main workspace preview reveals float/tile, minimize,
maximize/restore, and close. The desktop snapshot supplies visible frame
rectangles in front-to-back order. Shell projects the rectangles using the
pane's centered zoom and sends the selected action with the window ID. Villain
checks workspace visibility before applying the command. Actions keep Overview
open and use the existing bounded desktop action worker.

Dragging a window from the main preview to another workspace thumbnail or
side preview moves it and keeps Overview open on the source workspace. Shell
tracks the window and highlights the destination during the gesture. Escape
cancels the drag. Villain
validates both workspace IDs and the visible window before using the same
transient-family move as the keyboard shortcut. The private command ships
with the coordinated Shell and Villain build and needs no configuration change.
