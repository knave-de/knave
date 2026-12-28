# Session lifecycle

`knave session start` validates configuration and starts Villain in a private
process mode. Direct sessions use TTY/DRM. Nested sessions use Winit.

## Startup

The supervisor snapshots existing Wayland sockets and waits for a new
compositor-owned socket before launching Shell. It hosts the enabled resident
layer-shell surfaces (bars, initially hidden Overview, Quick Settings, and
Notifications panels) inside one shared `shell-host` process. The host also
draws one static `wl_shm` wallpaper per output from a single thread with its own
Wayland connection, so wallpapers stay off the GPU. Wallpapers follow
configuration reloads, and a cleared wallpaper draws black like the
compositor background. Notifications and Quick Settings run as threads of the
supervisor and outlive compositor restarts. After a restart, Quick Settings
sends Night Light to the new compositor. Villain toggles Overview through the
desktop contract. In direct sessions the Shell host also runs the native
Polkit agent for the current logind session, so the agent restarts with the
host.

Bars, wallpapers and banners exist on each output listed in the desktop
snapshot's `outputs`, and the host adds or removes them when that list changes.
Session roles therefore do not depend on the number of displays.

The agent displays prompts, errors and informational messages from the Polkit
PAM conversation. A PAM policy with `pam_fprintd` can present scan instructions,
retry messages and a subsequent password prompt in the same dialog. The PAM
policy controls fingerprint timeouts, retry limits and password fallback.
Knave's installer leaves the host PAM policy in place. The current session
locker uses Swaylock and has its own PAM policy.

Helpers share a process when they share a lifetime and failure domain. Each
extra process costs about 2.5 MiB of private memory for relocated code,
allocator state and stacks. Keep a helper separate only when it must outlive
or supervise another.

On recognized Mesa/NVIDIA hybrid systems with a Mesa-driven direct display,
the supervisor uses Mesa EGL for Villain and the resident Shell host. It keeps
the compositor's DRM selection, honors explicit graphics overrides, and keeps
its automatic choice out of launched applications.

The supervisor waits for Villain's first desktop answer as long as Villain is
running, up to two minutes, because loading and GPU setup can take many
seconds on a cold disk or under memory pressure. It logs once when startup
passes ten seconds.

For direct Intel sessions, the supervisor disables Mesa buffer-object reuse in
Villain and the Shell host so deleted render targets and hidden surfaces'
swapchains can be released when rendering goes idle. Launched applications keep
their normal driver settings. An explicit `bo_reuse` environment setting takes
precedence.

Startup commands run as executable/argument arrays after Shell starts. They
inherit Knave's Wayland display and, if ready within 60 seconds, Villain's
XWayland display. Spawn errors are logged. Commands that exit are reaped, and
a compositor restart relaunches them against the replacement display.

Login sessions also start [XDG autostart] entries after the configured
commands, with the same environment and lifecycle. The supervisor reads
`$XDG_CONFIG_HOME/autostart` and then each `$XDG_CONFIG_DIRS/autostart` once at
startup. A user file masks a system file of the same name. Entries are skipped
when `Hidden=true`, `X-GNOME-Autostart-enabled=false`, `OnlyShowIn`/`NotShowIn`
excludes `Knave`/`Villain`, or `TryExec` is missing. `Terminal=true` and
malformed `Exec` entries are logged and skipped. Delays, phases and
desktop-specific conditions are ignored, and at most 64 entries start. Nested
sessions skip autostart because their enclosing session already ran it.

[XDG autostart]: https://specifications.freedesktop.org/autostart-spec/latest/

Startup commands and Villain-launched apps prefer native Wayland. Knave
supplies backend preferences for GTK, Qt, Firefox, and Electron versions that
honor the Ozone environment hint. Inherited environment variables override
those defaults, and Villain's environment file takes precedence for its app
launches. XWayland is available for X11 apps. To choose it for an individual
app, use the app's backend flag or set its toolkit variable in the launch
command, such as `env GDK_BACKEND=x11 app` for GTK or
`env QT_QPA_PLATFORM=xcb app` for Qt. `XDG_SESSION_TYPE` describes the session
and does not select the app's backend.

Knave uses `dconf` to apply session-local GTK window-button settings. Running
processes never reload that database, so the session also exports
`GTK_USE_PORTAL=1`. GTK3 then reads settings from the Knave portal, as GTK4
already does, and follows later changes live. This also routes GTK3 file
choosers and URI opening through the portal. The direct session exports its
activation environment and starts its own `knave-session@.target`. The target
survives compositor restarts. On logout the supervisor stops its instance,
restores `GTK_USE_PORTAL`, and clears shared activation variables only while it
still owns the profile and display. Nested sessions leave the host activation
environment alone.


## Display changes

In direct sessions Villain rescans connectors after a udev change on its DRM
device and after a VT switch or resume. Rescans wait until the session is active.

- Outputs keep the kernel's connector order, so the layout matches a fresh start.
  Workspaces keep their IDs: windows on an unplugged display stay reachable on the
  remaining ones and return when it is plugged in again. A new display can
  therefore take over a workspace that another one was showing.
- When the last display disconnects, its output stays as a placeholder so windows
  and panels survive monitors that disconnect when powered off. Starting without
  any display is still an error.
- Layer surfaces that chose an output close with it. Surfaces placed by Villain
  move to the primary output.
- A new display must show the lock before a pending lock is confirmed.
- Runtime output changes (power, gamma, output management) are dropped with the
  display. Configured modes, scales and positions apply again on reconnect. A
  lone display ignores its configured position.

Not handled: a second GPU, and DisplayPort link retraining when the connector
stays connected.

## Update checks

A session of an installed Knave also runs a small service thread that checks
for new releases and offers the update through a notification. It owns a timer
only while checks are enabled, stops with the session, and never kills a
running installer. See [updates](updates.md).

## Recovery and shutdown

- Partial startup is cleaned up before returning an error.
- With restarts enabled, each supervised role gets three retries after
  100, 200 and 400 ms. A minute of stability resets the budget. Exhausting a
  Shell role's budget leaves that role stopped. A compositor restart replaces
  its dependents, and a failed recovery ends the session.
- XWayland recovery belongs to Villain. Native windows survive a server loss.
  Villain retries after 0.5, 1 and 2 seconds. X11 apps need to be relaunched.
- Logout or a successful compositor exit tears down the session. SIGINT and
  SIGTERM signal the tracked direct children, allow a shared two-second grace
  period, then kill and reap remaining children. The compositor owns cleanup
  of its display socket and lock.

## Lock ownership

`knave lock` requests a lock over the desktop control socket. Villain starts
a dedicated `knave lock` process and grants `ext-session-lock-v1` on its private
Wayland connection. Knave Shell draws the lock UI and checks the account
through PAM and fprintd. Password authentication uses the system
`knave-lock` PAM service when present and otherwise uses `login`. Villain
blocks desktop input and capture
while locked and confirms the lock after presentation on every output.
If the locker dies, the desktop remains covered and physical keyboard input
can start a replacement. A lock marker makes the supervisor end the session
if the compositor dies while locked.

On direct sessions, the Quick Settings service listens for logind lock and
sleep events, holding a delay inhibitor until lock confirmation or the
system deadline. Hardware scanout and suspend need direct-session validation.

See [desktop testing](../desktop-testing.md) and
[configuration contracts](configuration.md).
