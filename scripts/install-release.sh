#!/usr/bin/env bash
# Installs the prebuilt knave executable and desktop data from this directory.
# Never builds anything. Shipped as install.sh inside the release tarball and
# also used by scripts/install.sh, so both install identical files.
set -euo pipefail

usage() {
    cat <<'USAGE'
Usage: ./install.sh [--user | --system | --prefix PATH] [--register-session] [--force] [--uninstall]

Installs the prebuilt knave executable, desktop data and wallpapers.

  --user              install to ~/.local (honors XDG_BIN_HOME and XDG_DATA_HOME); default
  --system            install to /usr/local (override with PREFIX) and register the
                      Wayland login session; uses sudo only when needed
  --prefix PATH       install to PATH/bin and PATH/share without registering the session
  --register-session  also write /usr/share/wayland-sessions/knave.desktop with sudo
                      (implied by --system)
  --force             install even though this system's distribution differs from the
                      one this tarball was built for (missing libraries still abort)
  --uninstall         remove exactly the files this script installs; needs nothing else
                      from the tarball, so keeping install.sh is enough

Before installing, the tarball's BUILDINFO distro is compared with /etc/os-release
(ID and ID_LIKE) and the binary is checked with ldd for missing libraries.

KNAVE_WAYLAND_SESSIONS_DIR overrides /usr/share/wayland-sessions and KNAVE_OS_RELEASE
overrides /etc/os-release, for packagers and tests.
USAGE
}

die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

mode=
register_session=false
uninstall=false
force=false
prefix=${PREFIX:-/usr/local}
while (($# > 0)); do
    case "$1" in
        --user | --system)
            [[ -z $mode || $mode == "${1#--}" ]] || { usage >&2; exit 2; }
            mode=${1#--}
            ;;
        --prefix)
            (($# >= 2)) || { printf -- '--prefix requires a path\n' >&2; exit 2; }
            [[ -z $mode ]] || { usage >&2; exit 2; }
            mode=prefix
            prefix=$2
            shift
            ;;
        --register-session) register_session=true ;;
        --force) force=true ;;
        --uninstall) uninstall=true ;;
        -h | --help) usage; exit 0 ;;
        *) printf 'unknown option: %s\n' "$1" >&2; usage >&2; exit 2 ;;
    esac
    shift
done
mode=${mode:-user}
[[ $mode == system ]] && register_session=true

bundle_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)

if [[ $mode == user ]]; then
    bin_dir=${XDG_BIN_HOME:-${HOME:?HOME is not set}/.local/bin}
    data_dir=${XDG_DATA_HOME:-${HOME:?HOME is not set}/.local/share}
else
    bin_dir=$prefix/bin
    data_dir=$prefix/share
fi
session_dir=${KNAVE_WAYLAND_SESSIONS_DIR:-/usr/share/wayland-sessions}
for dir in "$bin_dir" "$data_dir" "$session_dir"; do
    [[ $dir == /* ]] || die "install paths must be absolute: $dir"
done
installed_bin=$bin_dir/knave
session_file=$session_dir/knave.desktop

# Source (relative to the bundle), install mode and destination of every file.
srcs=() modes=() dests=()
add() { srcs+=("$1"); modes+=("$2"); dests+=("$3"); }
add knave 755 "$installed_bin"
add share/systemd/user/knave-session@.target 644 "$data_dir/systemd/user/knave-session@.target"
add share/xdg-desktop-portal/villain-portals.conf 644 "$data_dir/xdg-desktop-portal/villain-portals.conf"
add share/applications/knave-mimeapps.list 644 "$data_dir/applications/knave-mimeapps.list"
add share/xdg-terminal-exec/knave-xdg-terminals.list 644 "$data_dir/xdg-terminal-exec/knave-xdg-terminals.list"
add README.md 644 "$data_dir/doc/knave/README.md"
add LICENSE 644 "$data_dir/doc/knave/LICENSE"
# Fixed list, so --uninstall needs nothing from the bundle but this script.
# stage-bundle.sh fails if the shipped wallpapers drift from it.
wallpapers=(dark-high-contrast dark-monochrome dark-standard light-high-contrast light-monochrome light-standard)
for base in "${wallpapers[@]}"; do
    add "share/knave/themes/knave/wallpapers/$base.png" 644 "$data_dir/knave/themes/knave/wallpapers/$base.png"
done
# Directories owned by Knave, removed on uninstall once empty.
owned_dirs=(
    "$data_dir/knave/themes/knave/wallpapers" "$data_dir/knave/themes/knave"
    "$data_dir/knave/themes" "$data_dir/knave" "$data_dir/doc/knave"
)

sudo_ready=false
# Runs a command, escalating with sudo only when $1 is yes and the nearest
# existing parent directory of $2 is not writable. User installs never escalate except
# for the login session file.
run_for() {
    local escalate=$1 target=$2 existing
    shift 2
    existing=$(dirname -- "$target")
    while [[ ! -e $existing ]]; do existing=$(dirname -- "$existing"); done
    if [[ $escalate == yes && $(id -u) -ne 0 && ! ( -d $existing && -w $existing && -x $existing ) ]]; then
        command -v sudo >/dev/null 2>&1 || die "$target needs root privileges, but sudo was not found"
        if ! $sudo_ready; then
            sudo -v || die "sudo authentication failed"
            sudo_ready=true
        fi
        sudo "$@"
    else
        "$@"
    fi
}

escalate=no
[[ $mode != user ]] && escalate=yes

# The session file must name the installed binary, wherever that is.
session_path_ok() {
    [[ $installed_bin =~ ^[A-Za-z0-9_./+@:-]+$ ]] ||
        die "cannot register the session: binary path has unsupported characters: $installed_bin"
}

if $uninstall; then
    for dest in "${dests[@]}"; do
        if [[ -e $dest || -L $dest ]]; then
            run_for "$escalate" "$dest" rm -f -- "$dest"
            printf 'removed %s\n' "$dest"
        fi
    done
    for dir in "${owned_dirs[@]}"; do
        # rmdir only succeeds on an empty directory, preserving user themes.
        [[ -d $dir ]] && run_for "$escalate" "$dir" rmdir -- "$dir" 2>/dev/null || true
    done
    if [[ -f $session_file ]] && grep -qxF "TryExec=$installed_bin" "$session_file"; then
        if $register_session; then
            run_for yes "$session_file" rm -f -- "$session_file"
            printf 'removed %s\n' "$session_file"
        else
            printf 'Note: %s still registers this install; rerun with --register-session to remove it.\n' "$session_file"
        fi
    elif $register_session && [[ -e $session_file ]]; then
        printf 'Warning: left %s in place; it does not point at %s.\n' "$session_file" "$installed_bin" >&2
    fi
    printf 'Uninstalled knave (%s)\n' "$mode"
    exit 0
fi

# A build for another distribution links sonames this system may not have.
# Skipped when there is no BUILDINFO (developer installs from a checkout).
buildinfo_value() { sed -n "s/^$1=//p" "$bundle_dir/BUILDINFO" | head -n 1; }
check_distro() {
    local built built_version os_release=${KNAVE_OS_RELEASE:-/etc/os-release} ids id_like
    [[ -f $bundle_dir/BUILDINFO ]] || return 0
    built=$(buildinfo_value distro)
    built_version=$(buildinfo_value distro_version)
    [[ -n $built ]] || die "BUILDINFO has no distro key"
    # shellcheck source=/dev/null
    ids=$( [[ -r $os_release ]] && . "$os_release" >/dev/null 2>&1 && printf '%s' "${ID-}" || true)
    # shellcheck source=/dev/null
    id_like=$( [[ -r $os_release ]] && . "$os_release" >/dev/null 2>&1 && printf '%s' "${ID_LIKE-}" || true)
    if [[ " $ids $id_like " != *" $built "* ]]; then
        if $force; then
            printf 'Warning: this tarball was built for %s %s but this system is %s (ID_LIKE: %s); continuing because of --force.\n' \
                "$built" "$built_version" "${ids:-unknown}" "${id_like:-none}" >&2
            return 0
        fi
        printf 'error: this tarball was built for %s %s, but this system is %s (ID_LIKE: %s).\n' \
            "$built" "$built_version" "${ids:-unknown}" "${id_like:-none}" >&2
        printf 'Download the %s tarball from the release page, or rerun with --force to install anyway.\n' "$built" >&2
        exit 1
    fi
    if [[ $ids != "$built" ]]; then
        printf 'Note: this tarball was built on %s %s; installing on %s (ID_LIKE: %s).\n' \
            "$built" "$built_version" "$ids" "$id_like" >&2
    fi
}

# Lists unresolved shared libraries so the user knows what to install.
check_libraries() {
    local line missing=()
    if ! command -v ldd >/dev/null 2>&1; then
        printf 'Warning: ldd not found; cannot check the binary for missing libraries.\n' >&2
        return 0
    fi
    # "lib.so => not found" is a missing library; "version `X' not found" means
    # the installed library (usually glibc) is older than the build's.
    while IFS= read -r line; do
        if [[ $line =~ ^[[:space:]]*([^[:space:]]+)\ =\>\ not\ found ]]; then
            missing+=("${BASH_REMATCH[1]}")
        elif [[ $line == *"not found (required by"* ]]; then
            missing+=("$line")
        fi
    done < <(ldd "$bundle_dir/knave" 2>&1 || true)
    if ((${#missing[@]} > 0)); then
        printf 'error: knave cannot run on this system:\n' >&2
        printf '  %s\n' "${missing[@]}" >&2
        printf 'Install the packages providing them (see "Install from a release" in README.md), then rerun.\n' >&2
        exit 1
    fi
}

for src in "${srcs[@]}"; do
    [[ -f $bundle_dir/$src ]] || die "bundle is incomplete: missing $src"
done
if $register_session; then
    session_path_ok
    [[ -f $bundle_dir/share/wayland-sessions/knave.desktop ]] || die "bundle is incomplete: missing share/wayland-sessions/knave.desktop"
fi
check_distro
check_libraries
command -v swaylock >/dev/null 2>&1 ||
    printf 'Warning: screen locking requires Swaylock and its PAM configuration on the target system.\n' >&2

# An unchanged session file needs no root, so a per-user update without a
# terminal (Knave's update notification) does not need sudo.
session_current=false
if $register_session; then
    session_tmp=$(mktemp -d)
    trap 'rm -rf -- "$session_tmp"' EXIT
    awk -v bin="$installed_bin" '
        /^Exec=/ { sub(/^Exec=[^ ]*/, "Exec=" bin) }
        /^TryExec=/ { $0 = "TryExec=" bin }
        { print }
    ' "$bundle_dir/share/wayland-sessions/knave.desktop" > "$session_tmp/knave.desktop"
    cmp -s "$session_tmp/knave.desktop" "$session_file" && session_current=true
fi

# Authenticate before writing anything so a refused sudo cannot leave a
# half-installed system.
if $register_session && ! $session_current; then
    run_for yes "$session_file" true
fi
for i in "${!srcs[@]}"; do
    run_for "$escalate" "${dests[$i]}" install -Dm"${modes[$i]}" "$bundle_dir/${srcs[$i]}" "${dests[$i]}"
done

if $register_session && ! $session_current; then
    run_for yes "$session_file" install -Dm644 "$session_tmp/knave.desktop" "$session_file"
fi

printf 'Installed knave (%s)\n' "$mode"
printf '  %s\n' "${dests[@]}"
if $register_session; then
    printf '  %s\n' "$session_file"
fi
case ":${PATH-}:" in
    *":$bin_dir:"*) ;;
    *) printf 'Note: %s is not in PATH.\n' "$bin_dir" ;;
esac
