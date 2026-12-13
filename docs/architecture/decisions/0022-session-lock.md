# 0022 — Session locking

Villain owns the lock boundary. A layer-shell overlay alone cannot prevent
input or capture. The compositor launches a foreground Swaylock process with
its own Wayland socket and advertises [ext-session-lock-v1](https://wayland.app/protocols/ext-session-lock-v1)
only on that connection. Swaylock owns PAM authentication. Knave never
receives a password through desktop IPC.

After spawning the locker, Villain immediately routes keyboard focus through
a grab, suppresses pointer and virtual input, rejects ordinary dispatches
and capture, and renders only lock surfaces over black. Lock requests wait
for every output (Winit submission or direct DRM flip completion). A timeout
returns an error without cancelling the shield. Only the owning lock object's
unlock request releases it. If Swaylock dies, the next physical key starts a
replacement while the desktop remains covered. A runtime marker named
`knave/locked-<compositor pid>` tells the supervisor to end the session if
a locked compositor crashes. This avoids restarting into an unlocked desktop.

The private Lock command is shared by the CLI and Quick Settings. The
session starts the settings service on direct logins even without a panel.
It handles the current logind session's Lock signal and holds a
[delay inhibitor](https://systemd.io/INHIBITOR_LOCKS/) for sleep.
PrepareForSleep releases it after lock confirmation and resume reacquires it.
The system can enforce its own delay limit. A missing locker, missing PAM
configuration or unavailable logind can compromise protection or prevent
unlocking. Quick Settings aborts Suspend on lock failure. Nested sessions
never subscribe to host sleep signals.

Physical input advances one idle deadline. Mapped visible surfaces using
idle-inhibit suppress automatic locking. Idle notification clients use the
standard ext-idle-notify protocol. Reconfiguring the timeout restarts the
deadline.

Deploy the matching executable with Swaylock and its PAM policy. Roll back
the executable together from an unlocked session. The optional timeout
requires no migration. Run the two-output test in docs/desktop-testing.md.
Direct TTY scanout, VT transitions, and actual sleep require hardware review.

Direct sessions use the same deadline for display power after locking.
Villain waits for lock confirmation and outstanding flips before clearing
each DRM surface. Physical activity resets damage and resumes scanout with
the lock still enforced. Nested sessions never control host displays.
Disable this behavior with `locked_power_off_seconds = 0` or roll back the
binary. Verify both CRTC active flags before and after waking in a DRM guest.
