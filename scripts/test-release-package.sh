#!/usr/bin/env bash
# Smoke-tests the tarball produced by scripts/package-release.sh <tag>:
# checksum, BUILDINFO, install into throwaway HOME/XDG dirs, then uninstall.
set -euo pipefail

if (($# != 1)); then
    printf 'Usage: scripts/test-release-package.sh <tag>\n' >&2
    exit 2
fi
tag=$1
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"

name="knave-${tag}-linux-x86_64"
fail() { printf 'FAIL: %s\n' "$*" >&2; exit 1; }

sha256sum -c SHA256SUMS.txt

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
tar -C "$work" -xzf "$name.tar.gz"
bundle=$work/$name

for key in name version tag commit knave_core knave_ui target; do
    [[ $(grep -c "^$key=" "$bundle/BUILDINFO") == 1 ]] || fail "BUILDINFO key $key missing or repeated"
done
[[ $(wc -l < "$bundle/BUILDINFO") == 7 ]] || fail "BUILDINFO must have exactly 7 keys"
grep -qx 'name=knave' "$bundle/BUILDINFO" || fail "BUILDINFO name"
grep -qx "tag=$tag" "$bundle/BUILDINFO" || fail "BUILDINFO tag"
grep -qx "knave_core=$tag" "$bundle/BUILDINFO" || fail "BUILDINFO knave_core"
grep -qE '^commit=[0-9a-f]{40}$' "$bundle/BUILDINFO" || fail "BUILDINFO commit"
grep -qx 'target=x86_64-unknown-linux-gnu' "$bundle/BUILDINFO" || fail "BUILDINFO target"

export HOME=$work/home XDG_DATA_HOME=$work/xdg-data XDG_BIN_HOME=$work/xdg-bin
mkdir -p "$HOME"
# The user install must not need or use root.
KNAVE_WAYLAND_SESSIONS_DIR=$work/sessions "$bundle/install.sh" --user

expected=(
    "$XDG_BIN_HOME/knave"
    "$XDG_DATA_HOME/systemd/user/knave-session@.target"
    "$XDG_DATA_HOME/xdg-desktop-portal/villain-portals.conf"
    "$XDG_DATA_HOME/applications/knave-mimeapps.list"
    "$XDG_DATA_HOME/xdg-terminal-exec/knave-xdg-terminals.list"
    "$XDG_DATA_HOME/doc/knave/README.md"
    "$XDG_DATA_HOME/doc/knave/LICENSE"
)
for wallpaper in "$bundle"/share/knave/themes/knave/wallpapers/*.png; do
    expected+=("$XDG_DATA_HOME/knave/themes/knave/wallpapers/$(basename -- "$wallpaper")")
done
for file in "${expected[@]}"; do
    [[ -f $file ]] || fail "not installed: $file"
done
[[ -x $XDG_BIN_HOME/knave ]] || fail "binary is not executable"
cmp "$bundle/knave" "$XDG_BIN_HOME/knave" || fail "installed binary differs from the bundle"
[[ -e $work/sessions/knave.desktop ]] && fail "user install registered the session"
[[ $("$XDG_BIN_HOME/knave" version) == knave\ * ]] || fail "installed binary does not report its version"

# Session registration with an absolute Exec, into a throwaway sessions dir.
KNAVE_WAYLAND_SESSIONS_DIR=$work/sessions "$bundle/install.sh" --user --register-session
grep -qx "Exec=$XDG_BIN_HOME/knave session start" "$work/sessions/knave.desktop" || fail "session Exec"
grep -qx "TryExec=$XDG_BIN_HOME/knave" "$work/sessions/knave.desktop" || fail "session TryExec"

KNAVE_WAYLAND_SESSIONS_DIR=$work/sessions "$bundle/install.sh" --user --register-session --uninstall
for file in "${expected[@]}" "$work/sessions/knave.desktop"; do
    [[ -e $file ]] && fail "not removed: $file"
done
[[ -d $XDG_DATA_HOME/knave ]] && fail "empty knave data directory left behind"
printf 'release package smoke test passed\n'
