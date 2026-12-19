# Knave Desktop Environment

Knave is a Linux desktop environment with automatic window tiling and a visual
Overview. Open apps side by side, switch workspaces, and manage windows from
Overview. Use Knave Settings to make the desktop your own.

https://github.com/user-attachments/assets/38f81c80-181a-476d-b38c-fd19781367c2

[Visit the Knave website](https://knave-de.github.io/)

## Configuration

Open [Knave Settings](https://github.com/knave-de/knave-settings) from the app
launcher. For options outside Settings, edit `~/.config/knave/config.toml`.
See the [configuration guide](https://knave-de.github.io/desktop/configuration/)
and [example TOML](config.example.toml).

## Installation

The installer builds and installs the release `knave` executable and desktop
data. Choose a user, system, or explicit prefix:

    scripts/install.sh --user
    scripts/install.sh --system
    scripts/install.sh --prefix /chosen/prefix

User installation places `knave` in `~/.local/bin` and the default theme
wallpapers in `~/.local/share/knave/themes/knave/wallpapers`.
System installation uses /usr/local (`bin` and `share`) and requests sudo when
necessary. It also registers **Knave** in `/usr/share/wayland-sessions` so you
can select it from a Wayland-capable display manager's session menu.
Installation is explicit and never writes to /usr/local without --system.

### Install from a release

Releases ship prebuilt x86_64 Linux tarballs, one per distribution because the
binary links distro-specific libraries. No Rust toolchain is needed:

    tar -xzf knave-vX.Y.Z-linux-x86_64-<distro>.tar.gz
    cd knave-vX.Y.Z-linux-x86_64-<distro>
    ./install.sh --user                 # or: --system, --register-session, --force, --uninstall

| Tarball (`<distro>`) | Built on | Use on |
| --- | --- | --- |
| `arch` | `archlinux:latest` (rolling; build date in the release notes) | Arch and derivatives |
| `fedora` | Fedora 45 | Fedora and derivatives |
| `debian` | Debian 13 (trixie) | Debian; Ubuntu and other `ID_LIKE=debian` systems new enough for Debian 13's libraries |

`install.sh` refuses a tarball built for a different distribution (it compares
`BUILDINFO` with `ID`/`ID_LIKE` in `/etc/os-release`; `--force` overrides) and
refuses to install when `ldd` reports missing libraries, listing them. Install
the runtime packages first:

- **Arch:** `pacman -S sqlite polkit glib2 libdrm mesa seatd systemd-libs libinput libxkbcommon`
- **Fedora:** `dnf install sqlite-libs polkit-libs glib2 libdrm mesa-libgbm libseat systemd-libs libinput libxkbcommon`
- **Debian:** `apt install libsqlite3-0 libpolkit-agent-1-0 libpolkit-gobject-1-0 libglib2.0-0t64 libdrm2 libgbm1 libseat1 libudev1 libinput10 libxkbcommon0`

Wayland, EGL and Vulkan libraries and a GPU driver are loaded at run time and
are not checked by the installer. Screen locking also needs `swaylock`.

`--user` installs into `~/.local` (honoring `XDG_BIN_HOME` and `XDG_DATA_HOME`);
`--system` installs into `/usr/local` (override with `PREFIX`) and registers the
login session. With `--user`, `--register-session` additionally writes
`/usr/share/wayland-sessions/knave.desktop` using sudo, the only root step.
`--uninstall` removes exactly what the install wrote and needs only `install.sh` (keep it to uninstall later). Verify downloads with
`sha256sum -c SHA256SUMS.txt`; `BUILDINFO` in each tarball records the tag,
commit, `knave-ui` version, and the distribution it was built on.

### Nightly channel

`.github/workflows/nightly.yml` builds one coordinated nightly every six hours
(and on manual dispatch): knave, the portal backend and the companion apps are
all built against the same knave commit and published together as the rolling
`nightly` pre-release (`knave-v<version>-nightly.<YYYYMMDD>.<run>` assets,
`SHA256SUMS.txt`, and a `nightly.toml` manifest). A scheduled run publishes
nothing when every repository's `master` is already at the commit recorded in
the current nightly or at its latest stable tag. Dispatch with `dry_run` to
build and assemble without publishing; only runs on `master` publish.
`scripts/nightly.py` holds the planning, pinning and verification logic.

## Command line

Use `knave --help` to discover commands, `knave config check` to validate your
configuration, and `knave reload` to apply live changes. From a running Knave
session, `knave dispatch screenshot region clipboard` copies a selected region
to the clipboard. `knave update` installs a newer release of an installed
Knave; set `[updates] check = false` to stop the notification. See the
[CLI reference](docs/architecture/cli.md) and [updates](docs/architecture/updates.md).

## Companion apps

[Notes](https://github.com/knave-de/knave-notepad) is Knave’s plain-text editor
with tabs and an autosaving note library.

## Contributing

See [architecture](docs/architecture/README.md) and
[desktop testing](docs/desktop-testing.md).
