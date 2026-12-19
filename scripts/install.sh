#!/usr/bin/env bash
set -euo pipefail

usage() {
    cat <<'USAGE'
Usage: scripts/install.sh [--user|--system|--prefix PATH]

Builds the single Knave executable (CLI, session, compositor, and shell process
modes) from this checkout and installs it with the desktop data, including the
default theme wallpapers. --user installs to ~/.local, --system installs to
/usr/local and registers the Wayland login session using sudo when needed, and
--prefix selects a staging prefix.

The install step is scripts/install-release.sh, the same one shipped in the
release tarball (see its --help for --register-session and --uninstall).
USAGE
}

install_args=(--user)
while (($# > 0)); do
    case "$1" in
        --user) install_args=(--user) ;;
        --system) install_args=(--system) ;;
        --prefix)
            if (($# < 2)); then
                echo "--prefix requires a path" >&2
                exit 2
            fi
            install_args=(--prefix "$2")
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
cargo build --profile dist --locked --manifest-path "$root/Cargo.toml" -p knave

stage="$(mktemp -d)"
trap 'rm -rf -- "$stage"' EXIT
bash "$root/scripts/stage-bundle.sh" "$stage"
"$stage/install.sh" "${install_args[@]}"
