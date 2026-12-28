# Configuration contracts

Use Knave Settings to configure the desktop. Edit
`~/.config/knave/config.toml` for options outside the app. See the
[configuration guide](https://knave-de.github.io/desktop/configuration/)
and [example TOML](../../config.example.toml).

## Ownership and writes

Knave applies built-in defaults, then system settings from
`knave/config.toml` under each absolute directory in `XDG_CONFIG_DIRS`,
then user settings from `$XDG_CONFIG_HOME/knave/config.toml`.
The first system directory listed has the highest system priority.
The default locations are `/etc/xdg` and `~/.config`. Missing files are
skipped. Tables merge field by field, and a higher-priority array replaces
the lower-priority array as a whole. Setting `KNAVE_CONFIG` selects a single
file over the built-in defaults.

Knave owns the typed schema and defaults. Villain receives the
`[compositor]` projection, and the session owns startup and Shell role
configuration. The current format uses no schema version.

Settings writers validate changes, preserve unknown source data and custom
bindings, and atomically update the user file with the changed settings.
An omitted field inherits its system value when present. Writers reject an
attempt to clear an inherited optional setting because TOML has no null value.
Writers take an advisory directory lock with a 2 second acquisition budget
and reread under the lock. They preserve concurrent edits to other sections
and reject conflicting changes to the same section. Binding entries replace
the built-in binding with the same keys, with the remaining built-in bindings
still active.

## Migration

The loader accepts only the current format. When a release stops accepting a
value that an earlier release wrote, add a step to `knave-config`'s
`migrate.rs` that edits the file, keeping comments and unknown keys.

`knave session start` runs the steps before reading the configuration. This
covers every user and every kind of install, including one-click updates, whose
installer runs as root and cannot tell whose files to change. The published
`install.sh` also runs `knave config migrate` for the invoking user, so apps
work before the next login. Files that need no change are not written. A file
that cannot be written is reported and left to startup recovery.

## Update checks

`[updates] check = true` (the default) lets an installed Knave look for a newer
release and notify once per version. `false` turns the periodic check off at
the next reload; `knave update` still works. The channel is not configured
here: it comes from the install record. See [updates](updates.md).

## Reload and recovery

`knave config check` validates the source and `knave reload` applies live
changes. Run `knave reload` after changing system configuration. The session's
Quick Settings service watches the user file's parent and the resolved symlink
target's parent, with a 250 ms debounce. Invalid or
temporarily missing files leave the active settings in place. Session-only
settings apply at the next login. Changes deferred while locked require a
reload after unlocking.

Successful startup saves a private, path-keyed last-good TOML under
`$XDG_STATE_HOME/knave`. Invalid configuration at login selects that copy
or defaults and skips saved autostart commands. A missing user file still
inherits system settings. Recovery leaves the original file available for repair.

See [window appearance](window-appearance.md) for renderer and decoration
contracts, and [session lifecycle](session.md) for startup behavior.
