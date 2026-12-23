# Update checks and one-click updates

## Context

`install.sh` (published at <https://knave-de.github.io/install.sh>) installs a
stable or nightly release set and leaves an install record:

- system install: `<prefix>/share/knave/install/installed` (`/usr/local` by default);
- `--user` install: `${XDG_DATA_HOME:-~/.local/share}/knave/install/installed`.

The record is `key=value` lines: `release`, `channel` (`stable` or `nightly`),
`date` (UTC RFC 3339, empty in older installs), `mode` (`system` or `user`),
`distro`, `session` and `components`. A Knave without a record (a cargo
build, a distribution package) never checks or updates itself.

## Decision

The session (`knave-session`, `updates` module) owns one service thread. The
`knave update` CLI shares its check and installer code.

**Record.** The record next to the running executable (`<prefix>/bin/knave`)
wins, then the user record, then the `/usr/local` system record. An
executable outside a `bin` directory, such as `target/debug/knave`, has no
install. The channel always comes from the record, never from configuration.

**Check.** The first check runs about five minutes after session start, then
every six hours; each wait has up to 10% random jitter. A network failure
backs off 10, 20, 40 minutes and so on, capped at six hours, and a success
resets it. Releases are fetched by spawning `curl -fsSL --max-time 20`
(https only, including redirects) with a bounded response size. An HTTP error
status, such as the nightly manifest not being published yet, is treated as
"nothing newer" without logging. Other failures are logged once per distinct
message.

| Channel | Source | Newer when |
| --- | --- | --- |
| stable | `releases/stable` (one `X.Y.Z` line) | the version is greater than the recorded release, compared numerically |
| nightly | `nightly.toml` on the `nightly` pointer release (`[release] version`, `tag`, `date`) | the version differs from the recorded one and the date is later |

A nightly record without a date accepts any different dated build. A manifest
without a date counts as oldest.

**Announcement.** The last announced version is stored in
`$XDG_STATE_HOME/knave/updates` (never in `config.toml`), and each version is
announced once per user. The service is an ordinary client of
`org.freedesktop.Notifications` on the session bus, as Villain's screenshot
notifier is: "Knave *version* is available" with an "Update" action. The
`knave-desktop-api` messages are unchanged. The bus connection exists only
while an offer or an update is pending.

**Update.** Clicking Update downloads `install.sh` into memory (size capped)
and runs it through `bash -s`, with the script on stdin, the installer's
documented `curl | bash` mode. A temporary file would be a window between
download and a root run in which another process of the user could replace it.

| Record mode | Command |
| --- | --- |
| `system` | `pkexec /bin/bash -s -- --system --yes --<channel>` (authorized by Knave's polkit agent) |
| `user` | `/bin/bash -s -- --user --yes [--no-session] --<channel>` |

`--no-session` is added only when the record says the original install did not
register the login session, so the installer rewrites the same record.
Progress and result replace one notification: "Updating Knave…", then
"Knave *version* installed — log out and back in to finish", "Knave update
failed" (the installer's last 20 lines go to the journal), or "Knave update
cancelled" for `pkexec` exit status 126 or 127.

One update runs at a time across the session and the CLI (an advisory `flock`
on `$XDG_STATE_HOME/knave/updates.lock`). The installer gets its own process
group and is never killed: ending the session while it runs abandons it to
finish.

A per-user install that registered the login session only needs `sudo` when
the session file would change (knave's installer skips an identical one). If
the binary path changed, the session has no terminal for `sudo`; use
`knave update` in a terminal.

**CLI.** `knave update --check` prints the installed and available versions
and exits 0 unless it could not find out. `knave update` runs the same
installer in the terminal, with its output visible, if a newer release exists.

**Configuration.** `[updates] check = true` (default) turns the periodic check
and its notification off when `false`. A reload applies it live: turning it off
cancels the timer and any in-flight download; turning it on starts the
initial delay again. `knave update` ignores it.

## Resource behavior

One thread and a current-thread runtime. With checks off and nothing pending it
waits on two channels: no timer, no wakeups, no bus connection, no child
process. With checks on, it has one timer per interval and at most one `curl`
process at a time (20 second limit, 64 KiB manifest or 2 MiB installer cap).
Installer output is retained as at most 16 KiB.

## Test overrides

For the desktop harness and tests; each accepts `file://` URLs where it takes a
URL. `KNAVE_UPDATE_RECORD` (a record path, bypassing discovery),
`KNAVE_UPDATE_SITE_URL`, `KNAVE_UPDATE_NIGHTLY_URL`,
`KNAVE_UPDATE_INSTALLER_URL`, `KNAVE_UPDATE_INITIAL_DELAY` and
`KNAVE_UPDATE_INTERVAL` (seconds).

## Affected components and rollout

`knave-config` (schema, writer), `knave-session` (service, reload hook),
`knave` (CLI). No contract with Villain, Shell or the portal changes. There is
no configuration migration: an absent `[updates]` section means `check = true`.
To roll back, set `check = false` or revert the change. The runtime state
files are safe to delete.

## Verification

Unit tests cover record parsing and discovery, version and date comparison,
backoff, announce-once, the curl wrapper, installer invocation, and the
service against a private bus. The desktop harness check is described in
[desktop testing](../desktop-testing.md#update-notification). `pkexec` is not
exercised by automated checks.
