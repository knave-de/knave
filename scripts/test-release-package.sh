#!/usr/bin/env bash
# Smoke-tests the tarball produced by scripts/package-release.sh <tag> (with the
# same KNAVE_RELEASE_VERSION/KNAVE_RELEASE_TAG overrides in the environment):
# checksum, BUILDINFO, installer guards, install into throwaway HOME/XDG dirs,
# then uninstall.
set -euo pipefail

if (($# != 1)); then
    printf 'Usage: scripts/test-release-package.sh <tag>\n' >&2
    exit 2
fi
tag=$1
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"

fail() { printf 'FAIL: %s\n' "$*" >&2; exit 1; }

archives=(knave-"$tag"-linux-x86_64-*.tar.gz)
((${#archives[@]} == 1)) && [[ -f ${archives[0]} ]] || fail "expected exactly one knave-$tag-linux-x86_64-<distro>.tar.gz"
archive=${archives[0]}
name=${archive%.tar.gz}
distro=${name##*-}
case $distro in arch | fedora | debian) ;; *) fail "unknown distro in archive name: $distro" ;; esac

sha256sum -c SHA256SUMS.txt

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
tar -C "$work" -xzf "$archive"
bundle=$work/$name

keys=$(cut -d= -f1 "$bundle/BUILDINFO" | paste -sd' ')
[[ $keys == "name version tag commit knave_core knave_ui target distro distro_version" ]] ||
    fail "unexpected BUILDINFO keys: $keys"
grep -qx 'name=knave' "$bundle/BUILDINFO" || fail "BUILDINFO name"
grep -qx "tag=${KNAVE_RELEASE_TAG-$tag}" "$bundle/BUILDINFO" || fail "BUILDINFO tag"
[[ -z ${KNAVE_RELEASE_VERSION-} ]] || grep -qx "version=$KNAVE_RELEASE_VERSION" "$bundle/BUILDINFO" || fail "BUILDINFO version"
grep -qx "knave_core=$tag" "$bundle/BUILDINFO" || fail "BUILDINFO knave_core"
grep -qE '^commit=[0-9a-f]{40}$' "$bundle/BUILDINFO" || fail "BUILDINFO commit"
grep -qx 'target=x86_64-unknown-linux-gnu' "$bundle/BUILDINFO" || fail "BUILDINFO target"
grep -qx "distro=$distro" "$bundle/BUILDINFO" || fail "BUILDINFO distro"
grep -qE '^distro_version=.+$' "$bundle/BUILDINFO" || fail "BUILDINFO distro_version"
if [[ $distro == arch ]]; then
    grep -qx 'distro_version=rolling' "$bundle/BUILDINFO" || fail "arch must record distro_version=rolling"
fi

export HOME=$work/home XDG_DATA_HOME=$work/xdg-data XDG_BIN_HOME=$work/xdg-bin
export KNAVE_WAYLAND_SESSIONS_DIR=$work/sessions
mkdir -p "$HOME"

# Guard: a system of an unrelated distribution is refused unless --force.
printf 'ID=other\nID_LIKE="unrelated"\n' > "$work/os-release-other"
if KNAVE_OS_RELEASE=$work/os-release-other "$bundle/install.sh" --user 2>"$work/err"; then
    fail "install on a mismatched distro should be refused"
fi
grep -q "built for $distro" "$work/err" || fail "mismatch message does not name the built distro"
[[ -e $XDG_BIN_HOME/knave ]] && fail "refused install still wrote files"
# Derivatives that name the distro in ID_LIKE are accepted.
printf 'ID=derivative\nID_LIKE="%s"\n' "$distro" > "$work/os-release-derived"
KNAVE_OS_RELEASE=$work/os-release-derived "$bundle/install.sh" --user >/dev/null 2>&1 || fail "ID_LIKE match should be accepted"
"$bundle/install.sh" --user --uninstall >/dev/null
KNAVE_OS_RELEASE=$work/os-release-other "$bundle/install.sh" --user --force >/dev/null 2>&1 || fail "--force should override the distro check"
"$bundle/install.sh" --user --uninstall >/dev/null

# Guard: unresolved libraries abort the install and are listed.
mkdir "$work/fake-bin"
printf '#!/bin/sh\necho "\tlibfake.so.1 => not found"\n' > "$work/fake-bin/ldd"
chmod +x "$work/fake-bin/ldd"
if PATH=$work/fake-bin:$PATH "$bundle/install.sh" --user --force 2>"$work/err"; then
    fail "install with a missing library should abort"
fi
grep -q 'libfake.so.1' "$work/err" || fail "missing library not listed"
[[ -e $XDG_BIN_HOME/knave ]] && fail "install with a missing library still wrote files"

# The user install must not need or use root.
"$bundle/install.sh" --user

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
"$bundle/install.sh" --user --register-session
grep -qx "Exec=$XDG_BIN_HOME/knave session start" "$work/sessions/knave.desktop" || fail "session Exec"
grep -qx "TryExec=$XDG_BIN_HOME/knave" "$work/sessions/knave.desktop" || fail "session TryExec"
# Reinstalling with an unchanged session file needs no root (updates from a
# notification have no terminal for sudo).
mkdir "$work/no-sudo"
printf '#!/bin/sh\nexit 1\n' > "$work/no-sudo/sudo"
chmod +x "$work/no-sudo/sudo"
chmod 555 "$work/sessions"
PATH=$work/no-sudo:$PATH "$bundle/install.sh" --user --register-session >/dev/null ||
    fail "reinstall with an unchanged session file needed sudo"
chmod 755 "$work/sessions"

# Offline uninstall: a website installer keeps only install.sh and BUILDINFO.
mkdir "$work/kept"
cp "$bundle/install.sh" "$bundle/BUILDINFO" "$work/kept/"
"$work/kept/install.sh" --user --register-session --uninstall
for file in "${expected[@]}" "$work/sessions/knave.desktop"; do
    [[ -e $file ]] && fail "not removed: $file"
done
[[ -d $XDG_DATA_HOME/knave ]] && fail "empty knave data directory left behind"

# Same for --system (temp PREFIX and sessions dir, so no sudo is involved).
PREFIX=$work/prefix "$bundle/install.sh" --system
[[ -x $work/prefix/bin/knave && -f $work/sessions/knave.desktop ]] || fail "system install"
grep -qx "Exec=$work/prefix/bin/knave session start" "$work/sessions/knave.desktop" || fail "system session Exec"
PREFIX=$work/prefix "$work/kept/install.sh" --system --uninstall
[[ -n $(find "$work/prefix" "$work/sessions" -type f) ]] && fail "system uninstall left files behind"
printf 'release package smoke test passed (%s)\n' "$distro"
