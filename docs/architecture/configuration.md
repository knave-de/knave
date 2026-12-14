# Configuration contracts

Use Knave Settings to configure the desktop. Edit
`~/.config/knave/config.toml` for options outside the app. See the
[configuration guide](https://knave-de.github.io/desktop/configuration/)
and [example TOML](../../config.example.toml).

## Ownership and writes

`knave-config` resolves `KNAVE_CONFIG` first, then
`$XDG_CONFIG_HOME/knave/config.toml`, with `~/.config` as the standard
default. Knave owns the typed schema and defaults. Villain receives the
`[compositor]` projection, and the session owns startup and Shell role
configuration. The current format uses no schema version.

Settings writers validate changes, preserve unknown source data and custom
bindings, and replace the file atomically. Writers take an advisory directory
lock with a 2 second acquisition budget and reread under the lock. They preserve
concurrent edits to other sections and reject conflicting changes to the same
section. Binding entries replace the default with the same keys, with the
remaining defaults still active.

## Reload and recovery

`knave config check` validates the source and `knave reload` applies live
changes. The session's Quick Settings service watches the file's parent and
the resolved symlink target's parent, with a 250 ms debounce. Invalid or
temporarily missing files leave the active settings in place. Session-only
settings apply at the next login. Changes deferred while locked require a
reload after unlocking.

Successful startup saves a private, path-keyed last-good TOML under
`$XDG_STATE_HOME/knave`. Invalid configuration at login selects that copy
or defaults and skips saved autostart commands. Starting with a missing file
selects defaults. Recovery leaves the original file available for repair.

See [window appearance](window-appearance.md) for renderer and decoration
contracts, and [session lifecycle](session.md) for startup behavior.
