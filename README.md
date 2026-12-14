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

## Command line

Use `knave --help` to discover commands, `knave config check` to validate your
configuration, and `knave reload` to apply live changes. From a running Knave
session, `knave dispatch screenshot region clipboard` copies a selected region
to the clipboard. See the [CLI reference](docs/architecture/cli.md).

## Companion apps

[Notes](https://github.com/knave-de/knave-notepad) is Knave’s plain-text editor
with tabs and an autosaving note library.

## Contributing

See [architecture](docs/architecture/README.md) and
[desktop testing](docs/desktop-testing.md).
