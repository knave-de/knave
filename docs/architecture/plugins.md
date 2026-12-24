# Plugin system

Status: accepted design

Desktop event subscriptions and status-bar contributions are the first two
extension points. Plugins are separate processes running with the user's OS
permissions. Knave grants govern access through the plugin API. The user must
trust installed code with the access their account already has.

## Runtime and protocol

The session owns connections, grants, and managed plugin processes. Managed
plugins receive a connected Unix socket at launch. Self-started clients use
a local listener and pair explicitly under a registered identity. The [plugin guide](../../plugins/README.md)
describes install, grants, and process control. Pairing
issues a revocable credential and authenticates the connection. It does not
attest the client's executable. Both paths use the same documented, versioned
external protocol. Internal desktop IPC keeps its coordinated-build contract.

Plugins request capabilities individually. The user approves and revokes
them through Knave. Remember decisions and prompt for newly requested grants.
Revocation immediately stops the corresponding stream or removes its UI.

- Notification titles are delivered when a notification is posted, with no
  replay or notification body.
- Workspace changes have a separate grant and a matching current-workspace
  query.
- A separate grant permits bar items with text, an optional icon and tooltip,
  and click events. Shell renders and styles them. Users configure placement.

Notification and workspace events originate in their owning components. The
session forwards only granted data and routes UI operations to Shell over
typed internal messages. Disconnect clients whose bounded queues fill and
remove their bar items. Reconnects resume live delivery.

The session stops and reaps managed plugins on shutdown. Unexpected exits
use bounded retries with backoff. Stop or disable cancels retries. Changes to
launch settings require a manual restart. A plugin can reload its own
settings. Grant revocation applies independently of process restart.

## Configuration and distribution

Typed settings live in `$XDG_CONFIG_HOME/knave/plugins.toml` (default
`~/.config/knave/plugins.toml`). Store registrations, developer mode, launch
and autostart settings, grants, and placement there. Settings writes validate
and replace the file atomically. Pairing credentials live separately.

Knave releases bundle a registry curated through pull requests in this
repository. Registry manifests identify the plugin, link its source, enumerate
the grants it may request, and pin platform-specific release artifacts and
checksums. A published release can include separately pinned resources. Users explicitly install and update packages. Verify each artifact
before exposing it in the per-user plugin directory. Packages supply a
manifest, executable entry point, and optional files. Installation runs no
package scripts and grants no permissions. Local registrations require
developer mode for both managed and self-started plugins.

## Rollout and verification

Existing sessions need no migration. With no plugins configured, Knave
starts none. Rollback is to disable the plugin service or run an earlier
Knave build, retaining user configuration and installed packages on disk.

Build the coordinated Knave workspace and run the nested desktop harness
with a notification-title watcher and a clickable bar item. Verify grant
denial and revocation, workspace query and live changes, bar item updates
and clicks, disconnect cleanup, registry installation and updates, and
managed restart and shutdown. Measure idle and active session resource
usage and bounded behavior with a stalled client.
