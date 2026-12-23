# Package versions

Cargo package and binary versions identify Knave, Villain, Shell, and portal
backend builds. Stable releases are tagged `vX.Y.Z` and must match the crate
version in `Cargo.toml`.

Coordinated nightly builds use `<base>-nightly.<YYYYMMDD>.<run>`. When a
component's `Cargo.toml` version is less than or equal to its highest `vX.Y.Z`
tag, `scripts/nightly.py` advances `<base>` to the next patch version after that
tag (for example, `0.0.2-nightly.*` after `v0.0.1`, and `0.0.3-nightly.*` after
`v0.0.2`). If `Cargo.toml` is already ahead of the latest stable tag, nightly
uses the `Cargo.toml` version as `<base>`. Each nightly publishes a permanent
dated prerelease tagged `v<release_version>`; previous dated prereleases are
kept.

The Knave desktop contract has no separate API version or negotiation. All
repositories that send or receive its messages update together. The `version`
commands report package identity and crate version; release tarballs record the
published nightly version and tag in `BUILDINFO`.

Wayland interface versions are defined and negotiated by their respective
protocols.
