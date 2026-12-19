#!/usr/bin/env bash
set -euo pipefail

usage() {
    cat <<'EOF'
Usage: scripts/install.sh [--user|--system|--prefix PATH]

Builds and installs the single Knave executable (CLI, session, compositor, and
shell process modes) and desktop data, including the default theme wallpapers.
--user installs to ~/.local, --system installs to /usr/local and registers the
Wayland login session using sudo when needed, and --prefix selects a staging
prefix.
EOF
}

prefix="${HOME}/.local"
register_session=false
while (($# > 0)); do
    case "$1" in
        --user)
            prefix="${HOME}/.local"
            register_session=false
            ;;
        --system)
            prefix="/usr/local"
            register_session=true
            ;;
        --prefix)
            if (($# < 2)); then
                echo "--prefix requires a path" >&2
                exit 2
            fi
            prefix="$2"
            register_session=false
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "unknown option: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
    shift
done

root="$(cd -- "$(dirname -- "$0")/.." && pwd)"
if ! command -v swaylock >/dev/null; then
    echo "Warning: screen locking requires Swaylock and its PAM configuration on the target system." >&2
fi
cargo build --profile dist --locked --manifest-path "$root/Cargo.toml" -p knave

install_cmd=(install)
if [[ "$prefix" == /usr/* ]] && [[ "$(id -u)" -ne 0 ]]; then
    install_cmd=(sudo install)
fi

"${install_cmd[@]}" -Dm755 "$root/target/dist/knave" "$prefix/bin/knave"
"${install_cmd[@]}" -Dm644 "$root/share/systemd/user/knave-session@.target" "$prefix/share/systemd/user/knave-session@.target"
"${install_cmd[@]}" -Dm644 "$root/crates/villain/share/xdg-desktop-portal/villain-portals.conf" "$prefix/share/xdg-desktop-portal/villain-portals.conf"
"${install_cmd[@]}" -Dm644 "$root/share/applications/knave-mimeapps.list" "$prefix/share/applications/knave-mimeapps.list"
"${install_cmd[@]}" -Dm644 "$root/share/xdg-terminal-exec/knave-xdg-terminals.list" "$prefix/share/xdg-terminal-exec/knave-xdg-terminals.list"
"${install_cmd[@]}" -Dm644 "$root/README.md" "$prefix/share/doc/knave/README.md"
for wallpaper in "$root"/share/knave/themes/knave/wallpapers/*.png; do
    "${install_cmd[@]}" -Dm644 "$wallpaper" "$prefix/share/knave/themes/knave/wallpapers/$(basename -- "$wallpaper")"
done
if "$register_session"; then
    "${install_cmd[@]}" -Dm644 "$root/share/wayland-sessions/knave.desktop" /usr/share/wayland-sessions/knave.desktop
fi
printf 'installed knave to %s/bin\n' "$prefix"
