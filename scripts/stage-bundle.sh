#!/usr/bin/env bash
# Stages the files shared by the release tarball and the developer installer so
# both install byte-identical content through scripts/install-release.sh.
set -euo pipefail

if (($# != 1)); then
    printf 'Usage: scripts/stage-bundle.sh <destination-directory>\n' >&2
    exit 2
fi

stage=$1
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
target_dir=${CARGO_TARGET_DIR:-$root/target}
binary="$target_dir/dist/knave"

if [[ ! -x $binary ]]; then
    printf 'missing %s; run: cargo build --profile dist --locked -p knave\n' "$binary" >&2
    exit 1
fi

mkdir -p "$stage"
install -m755 "$binary" "$stage/knave"
install -m755 "$root/scripts/install-release.sh" "$stage/install.sh"
install -m644 "$root/README.md" "$root/LICENSE" "$stage/"
install -Dm644 "$root/share/systemd/user/knave-session@.target" "$stage/share/systemd/user/knave-session@.target"
install -Dm644 "$root/crates/villain/share/xdg-desktop-portal/villain-portals.conf" "$stage/share/xdg-desktop-portal/villain-portals.conf"
install -Dm644 "$root/share/applications/knave-mimeapps.list" "$stage/share/applications/knave-mimeapps.list"
install -Dm644 "$root/share/xdg-terminal-exec/knave-xdg-terminals.list" "$stage/share/xdg-terminal-exec/knave-xdg-terminals.list"
install -Dm644 "$root/share/wayland-sessions/knave.desktop" "$stage/share/wayland-sessions/knave.desktop"

# install.sh lists the wallpapers itself so --uninstall works without the
# bundle; refuse to package if the shipped set differs from that list.
mapfile -t listed < <(sed -n 's/^wallpapers=(\(.*\))$/\1/p' "$root/scripts/install-release.sh" | tr ' ' '\n' | sort)
mapfile -t shipped < <(cd "$root/share/knave/themes/knave/wallpapers" && for f in *.png; do printf '%s\n' "${f%.png}"; done | sort)
if [[ ${#listed[@]} -eq 0 || "${listed[*]}" != "${shipped[*]}" ]]; then
    printf 'wallpapers in share/ (%s) differ from the list in scripts/install-release.sh (%s)\n' "${shipped[*]}" "${listed[*]}" >&2
    exit 1
fi
for base in "${listed[@]}"; do
    install -Dm644 "$root/share/knave/themes/knave/wallpapers/$base.png" "$stage/share/knave/themes/knave/wallpapers/$base.png"
done
