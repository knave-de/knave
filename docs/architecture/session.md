# Session lifecycle

Knave is the desktop environment entrypoint. The session supervisor owns
process lifecycle; it does not implement compositor policy, window management,
rendering, or shell composition.

## Startup

1. Load and validate ~/.config/knave/config.toml through knave-config.
2. Prepare the session-local locked dconf window-button policy, then snapshot
   existing wayland-* Unix sockets in XDG_RUNTIME_DIR. During discovery only,
   hold path handles to distinguish unchanged sockets from replacements at the
   same name after a crash. The supervisor never unlinks a display socket.
3. Start the running executable in its private compositor mode with KNAVE_SESSION=1. The backend
   field selects Villain's production TTY path or nested Winit path.
4. Wait for a new compositor-owned wayland-* socket and query Villain's
   displayed workspaces, while checking that the compositor has not exited.
5. Start each configured shell role with WAYLAND_DISPLAY set to that socket.
   Start a second bar and wallpaper when Villain reports two active outputs.
6. Wait briefly for Villain's XWayland readiness status when startup commands
   are configured.
7. Start each configured `session.startup` command with the session displays.
8. Supervise session components until shutdown or a bounded failure policy is reached.

Session startup requires `dconf` and forces the GSettings window-button layout
to `:minimize,maximize,close` inside the Knave process/activation environment without rewriting the
user's saved preference. The policy survives component restarts and is removed
on normal session shutdown. See [the window-control policy](decisions/0019-session-window-controls-policy.md)
for dependency failures, activation cleanup, nested isolation, and rollback.

The supervisor does not attach to GNOME, KDE, Qt, or another host desktop.
Winit is a nested development and test backend; direct TTY/DRM is the
production path.

## Configuration

The [session] table is owned by Knave:

- backend: auto, tty, or winit;
- restart_on_failure: whether failed components may be restarted.

The [shell] table controls session-owned shell roles. `start_bar` is normally
true. `start_overview_service` defaults to true and starts one persistent,
initially hidden Overview process for the Wayland session. Villain toggles its
visibility; it does not spawn Overview processes. Setting the option false
disables that session service. Runtime state and socket identity are discovered
at startup; they are not persisted in config.toml.

The supervisor starts one `polkit-agent` Shell role for direct sessions. It
shares the other roles' bounded restart and cleanup policy. The native agent registers for the current logind
session; a missing system service or logind session is logged without ending
the desktop. Winit sessions skip this role; Auto with an inherited display also
skips it to protect the enclosing desktop. Select `backend = "tty"` explicitly
when launching directly with inherited display variables. See [ADR 0015](decisions/0015-native-polkit-agent.md).

Each `[[session.startup]]` entry supplies a direct executable and argument
array. Entries start after the shell roles have been started, inherit the
session environment, receive the session's `WAYLAND_DISPLAY`, and do not inherit
`WAYLAND_SOCKET` from a host session. Knave waits up to five seconds for
Villain's XWayland status; when ready, its `DISPLAY` value is passed to startup
commands. When XWayland is unavailable or times out, Wayland startup continues
without a `DISPLAY` value. A spawn failure is logged and startup continues; an
entry that exits is reaped without affecting the session.
These processes are stopped on logout and relaunched after a compositor
restart. They are not restarted when they exit on their own, and they do not
participate in the shell restart policy. Like the other session children, only
the direct child is tracked. Configuration changes apply on the next session
start.

All owned children launch the same executable with private `--internal` modes.
There are no Shell capability-probe processes or separately selected component
binaries. Quick Settings service runs as another process mode; notification
service remains owned by the supervisor. Tray dialogs and the privileged
charge-limit helper also select modes of that executable. `--internal` is a
launch detail, not an authorization boundary: Polkit still authorizes privilege.
The matching portal backend launches consent dialogs through the same private
Shell mode, preserving its standard external D-Bus interfaces.

## Failure and shutdown behavior

Readiness, spawn, and partial-start failures terminate already-started
children before returning an error. SIGINT and SIGTERM set an atomic shutdown
flag; the supervisor signals startup commands, shell roles, wallpaper and
Villain before waiting. They share one two-second grace period. It then
force-kills and reaps remaining direct children.

A successful compositor exit (including `knave dispatch quit`) ends the
session successfully, stops and reaps the shell roles and wallpaper, and never
restarts the compositor, regardless of `restart_on_failure`.

Each shell role and the compositor have independent budgets of three retries
after 100, 200 and 400 ms. Running for 60 seconds restores the full budget.
A failed shell role stays stopped when retries are disabled or exhausted.
Other roles and applications continue running. A compositor failure still
requires restarting its dependents and ends the session if recovery fails.
The current implementation
supervises direct children; process-group supervision and service-manager
integration are separate future work.

### Logging out

Quick Settings asks for confirmation before Log out. Cancel or Escape keeps
the session open. Confirming sends the private Logout command to Knave's
session service, which dispatches Quit to Villain for normal session shutdown.
Unsaved application work may be lost.

## Resource limits

The loop has one supervisor thread and a 50 millisecond state poll only while
the session is active. Wayland socket discovery is bounded to startup and
compositor restart. There is no unbounded queue, watcher, worker pool, or
parallel restart fan-out. Shell startup is sequential and partial startup is
cleaned up.

Future lifecycle changes must record CPU, memory, process, descriptor, wakeup,
retry, and shutdown effects as required by the performance policy.

## Verification and rollback

Unit tests cover socket filtering and restart backoff. Cargo tests, strict
Clippy, release builds, installer checks, and diff checks are required for
changes to this crate.

Compilation does not prove direct TTY, DRM, Wayland, GPU, or installed-binary
behavior. Before rollout, exercise knave session check, an isolated Winit
session, and a real logged-in TTY session with signal and child-failure tests.
Rollback is the prior Knave/Villain/Shell version combination and the
unchanged canonical config file; no migration deletes source values.

### Direct-session activation lifetime

The direct compositor starts a per-supervisor `knave-session@.target` after
importing the activation environment. The target pulls in the user manager's
`graphical-session.target` and survives compositor restarts. Install the template
with the executable. A missing user manager or target is logged and does not
prevent the compositor starting.

Only direct activation marks the session profile for cleanup. At logout the
supervisor stops its own target instance. Before restoring the GTK environment
and clearing display, desktop identity and portal variables, it checks that the
user manager still identifies the same Knave profile and Wayland socket.
D-Bus receives empty values and systemd removes the variables. If ownership
cannot be checked, cleanup preserves the profile and leaves shared variables
alone. Nested sessions never start or stop the target. No configuration
migration is needed. Roll back the binary and remove the template after logout.

### XWayland recovery

If a running XWayland disconnects, Villain drops its windows and forwarded
selections. Native Wayland applications stay open. X11 applications must be
relaunched after the replacement server becomes ready. Villain retries after
0.5, 1 and 2 seconds, resetting the budget after a minute of stable operation.
A missing server at login or exhausted retries leaves a Wayland-only session.
