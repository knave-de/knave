#!/usr/bin/env bash
set -euo pipefail

if (($# < 1 || $# > 2)); then
    printf 'Usage: [KNAVE_RELEASE_VERSION=<v>] [KNAVE_RELEASE_TAG=<t>] scripts/package-release.sh <tag> [arch|fedora|debian]\n' >&2
    exit 2
fi

tag=$1
if ! [[ $tag =~ ^v[0-9A-Za-z][0-9A-Za-z._-]*$ ]]; then
    printf 'invalid release tag: %s\n' "$tag" >&2
    exit 2
fi
# The coordinated nightly (.github/workflows/nightly.yml) passes the dated
# prerelease version and tag explicitly so BUILDINFO matches the published
# release even when Cargo.toml still holds the previous stable version. Unset
# means an ordinary release, where BUILDINFO mirrors <tag> and the package
# version.
for var in KNAVE_RELEASE_VERSION KNAVE_RELEASE_TAG; do
    if [[ -v $var && ! ${!var} =~ ^[0-9A-Za-z][0-9A-Za-z._+-]*$ ]]; then
        printf '%s is not a valid BUILDINFO value: %q\n' "$var" "${!var}" >&2
        exit 2
    fi
done
if [[ $(uname -s)-$(uname -m) != Linux-x86_64 ]]; then
    printf 'release packaging supports only x86_64 Linux\n' >&2
    exit 1
fi

# Tarballs are per distribution because the binary links distro-specific
# sonames, so the build host must be (or derive from) the target distribution.
os_release=${KNAVE_OS_RELEASE:-/etc/os-release}
[[ -r $os_release ]] || { printf 'cannot read %s\n' "$os_release" >&2; exit 1; }
# shellcheck source=/dev/null
host_ids=$(. "$os_release" && printf '%s %s' "${ID-}" "${ID_LIKE-}")
# shellcheck source=/dev/null
host_version=$(. "$os_release" && printf '%s' "${VERSION_ID-}")
distro=${2-}
if [[ -z $distro ]]; then
    for candidate in $host_ids; do
        case $candidate in arch | fedora | debian) distro=$candidate; break ;; esac
    done
fi
case $distro in
    arch | fedora | debian) ;;
    *) printf "unknown distro '%s'; supported: arch fedora debian (host: %s)\n" "${distro:-?}" "$host_ids" >&2; exit 2 ;;
esac
[[ " $host_ids " == *" $distro "* ]] || {
    printf 'cannot package for %s on this host (%s)\n' "$distro" "$host_ids" >&2
    exit 1
}
if [[ $distro == arch ]]; then
    distro_version=rolling
else
    distro_version=$host_version
fi
[[ -n $distro_version ]] || { printf 'VERSION_ID missing from %s\n' "$os_release" >&2; exit 1; }

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
project_dir=$(cd -- "$script_dir/.." && pwd)
cd "$project_dir"

name="knave-${tag}-linux-x86_64-${distro}"
archive="$name.tar.gz"
stage="dist/$name"

# `cargo pkgid` prints `<source>#<name>@<version>` or `<source>#<version>`.
pkgid=$(cargo pkgid --locked -p knave)
version=${pkgid##*#}
version=${version##*@}
if [[ -z $version ]]; then
    printf 'could not determine the knave package version from %s\n' "$pkgid" >&2
    exit 1
fi

# The website installer rejects release sets whose components were built
# against different knave-ui versions, so exactly one must be locked.
mapfile -t ui_versions < <(awk '
    /^\[\[package\]\]/ { name = ""; next }
    /^name = / { gsub(/"/, "", $3); name = $3 }
    /^version = / && name == "knave-ui" { gsub(/"/, "", $3); print $3 }
' Cargo.lock | sort -u)
if ((${#ui_versions[@]} != 1)); then
    printf 'expected exactly one knave-ui in Cargo.lock, found: %s\n' "${ui_versions[*]:-none}" >&2
    exit 1
fi

commit=$(git rev-parse HEAD)
if ! [[ $commit =~ ^[0-9a-f]{40}$ ]]; then
    printf 'unexpected commit id: %s\n' "$commit" >&2
    exit 1
fi
if [[ -n $(git status --porcelain --untracked-files=no) ]]; then
    printf 'Warning: working tree has uncommitted changes; BUILDINFO commit may not match the binary.\n' >&2
fi

rm -rf dist "$archive" SHA256SUMS.txt
bash scripts/stage-bundle.sh "$stage"

# A stale binary would silently ship the wrong version. The binary reports
# the crate version even in a nightly, whose BUILDINFO version is longer.
built=$("$stage/knave" version)
if [[ $built != "knave $version" ]]; then
    printf "binary reports '%s' but the package version is '%s'\n" "$built" "$version" >&2
    exit 1
fi

# Contract: plain key=value, read by the website installer.
cat > "$stage/BUILDINFO" <<BUILDINFO
name=knave
version=${KNAVE_RELEASE_VERSION-$version}
tag=${KNAVE_RELEASE_TAG-$tag}
commit=$commit
knave_core=$tag
knave_ui=${ui_versions[0]}
target=x86_64-unknown-linux-gnu
distro=$distro
distro_version=$distro_version
BUILDINFO

tar --sort=name --owner=0 --group=0 --numeric-owner \
    --mtime="@$(git log -1 --format=%ct)" \
    -C dist -cf - "$name" | gzip -n > "$archive"
sha256sum "$archive" > SHA256SUMS.txt
printf 'Packaged %s and SHA256SUMS.txt\n' "$archive"
