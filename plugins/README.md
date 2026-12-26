# Knave plugins

A plugin is an external program. It can subscribe to desktop events or
contribute a Shell-rendered status-bar item. Knave runs plugins with your
account's permissions. Only install code you trust.

## Install and manage

- `knave plugin list` lists entries in the current Knave release's registry.
- `knave plugin install ID` installs a release. `knave plugin update ID` selects
  the release in the bundled registry. Restart a running plugin to use it.
- `knave plugin restart ID` starts or restarts a managed plugin in the current
  desktop session. Set `autostart = true` under its registration in
  `$XDG_CONFIG_HOME/knave/plugins.toml` to launch it at login.
- `knave plugin requests` lists outstanding permission requests.
  Use `knave plugin grant ID CAPABILITY`, `deny ID CAPABILITY`, or
  `revoke ID CAPABILITY`. Changes to access apply to running clients. A
  client can retry a subscription or update after the grant is approved.
- `knave plugin place ID left|center|right|hidden` configures its bar group.
  The Shell gives existing bar modules priority when space is limited.
- `knave plugin stop ID` stops a managed plugin. `knave plugin unpair ID`
  revokes the credential for self-started clients.

## Run the examples

Enable developer mode and register the example scripts in
`~/.config/knave/plugins.toml`. Replace each path with the path in your checkout.

```toml
developer_mode = true

[plugins.notification-watcher]
source = { kind = "local", command = ["/checkout/knave/plugins/examples/notification-watcher.py"] }

[plugins.click-counter]
source = { kind = "local", command = ["/checkout/knave/plugins/examples/click-counter.py"] }
bar_group = "center"
```

Run `knave plugin restart notification-watcher` and
`knave plugin restart click-counter` to have the examples request their
permissions. Run `knave plugin requests`, approve the displayed grants and
restart each example. The watcher prints newly posted titles to the session
log. The counter renders in the bar and updates on click. To run an example
from a terminal, pair it with `knave plugin pair ID` and run its script. The
sample client reads the credential Knave saved in the config directory.

## Submit an entry

Open a PR against [registry/index.toml](registry/index.toml). Use a lowercase
plugin ID, link the source repository, provide a version and enumerate the
grants the release may request. Each platform pins an HTTPS executable
artifact and its SHA-256 hash. Optional resource paths are relative to the
installed executable's `resources/` sibling directory. Packages use no
installation hooks. The installer uses `curl` and `sha256sum`.

```toml
[plugins.example]
source = "https://example.org/example"
version = "1.0.0"
grants = ["status_bar.add_item"]

[plugins.example.platforms.linux-x86_64.executable]
url = "https://example.org/releases/example-1.0.0"
sha256 = "<64 hexadecimal characters>"
```

See the [protocol reference](protocol.md).
