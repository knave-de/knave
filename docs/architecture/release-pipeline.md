# Release pipeline map

Knave ships two channels across a small set of repositories.

| Concern | Repository | Files | Trigger | Output |
| --- | --- | --- | --- | --- |
| Coordinated nightly (all 6 desktop components) | `knave-de/knave` | `.github/workflows/nightly.yml`, `scripts/nightly.py` | Every 6 hours (`cron: "0 */6 * * *"`) or `workflow_dispatch` | New dated prerelease `vX.Y.Z-nightly.YYYYMMDD.N` (kept permanently) with all tarballs, `SHA256SUMS.txt`, and `nightly.toml`; updates the floating `nightly` pointer release (`nightly.toml` only) |
| `knave` stable release | `knave-de/knave` | `.github/workflows/release.yml`, `scripts/package-release.sh` | Push tag `vX.Y.Z` | Arch, Fedora, and Debian tarballs + `SHA256SUMS.txt` on `knave-de/knave` |
| App stable releases (`knave-files`, `knave-notepad`, `knave-settings`, `knave-welcome`) | each app repo → `knave-de/.github` | `.github/workflows/release.yml` calling `knave-de/.github/.github/workflows/app-release.yml@master` | Push tag `vX.Y.Z` | Per-app tarball + `SHA256SUMS.txt` on that app repo |
| Portal stable release (`xdg-desktop-portal-knave`) | `knave-de/xdg-desktop-portal-knave` | `.github/workflows/release.yml` | Push tag `vX.Y.Z` | Portal tarball + `SHA256SUMS.txt` on `xdg-desktop-portal-knave` |
| UI crates (`knave-ui`, `knave-renderer`, `knave-app`) | `knave-de/knave-ui` | `.github/workflows/release.yml` | Push tag `vX.Y.Z` | Crates published to crates.io (not part of the desktop tarball set) |
| Dependency policy & graph | `knave-de/.github` | `release-graph.toml`, `actions/check-dependencies/`, `docs/release-pipeline.md` | Called by release/CI workflows | Enforces matching `knave-ui` versions and `knave` Git pins |
| Website installer & stable manifest | `knave-de/knave-de.github.io` | `public/install.sh`, `public/releases/stable`, `public/releases/<version>.toml` | Deploy on `master` | Serves `install.sh` and the current stable release set |

## How nightly discovery works

1. `knave-de/knave`'s `nightly.yml` builds `knave` (Arch, Fedora, Debian) and the
   five consumer repos against the same `knave` commit.
2. Scheduled runs skip if every repo's `master` commit already matches either
   the last nightly pointer notes or that repo's highest `vX.Y.Z` tag.
3. The workflow creates a permanent prerelease tagged
   `v<release_version>` containing all eight tarballs, `SHA256SUMS.txt`, and
   `nightly.toml` (including `tag = "v<release_version>"`).
4. Only after that prerelease is published does the workflow update the
   floating `nightly` release so it contains only `nightly.toml` (no duplicate
   tarballs) and notes listing every component commit for the next skip check.
5. `install.sh` and `knave-session` both read `nightly.toml` from the stable
   `releases/download/nightly/nightly.toml` URL; `install.sh` then downloads
   `SHA256SUMS.txt` and the tarballs from the dated `tag` recorded in
   `nightly.toml`.

## Release notes and commit history

- **Nightly releases** (`knave-de/knave`) append a repo-wise `## Commit history`
  section for all six desktop repositories, comparing each repository against
  the previous nightly commit (or its latest `vX.Y.Z` tag when no previous
  nightly exists).
- **Stable releases** (`knave`, the four app repos via `app-release.yml`,
  `xdg-desktop-portal-knave`, and `knave-ui`) include a repo-wise
  `## Commit history` section listing every commit between the previous
  `vX.Y.Z` tag and the current `vX.Y.Z` tag.

## Rollout order when changing the nightly manifest contract

1. Merge `knave-de/knave` and publish one nightly run so the `nightly` pointer
   contains the updated `nightly.toml`.
2. Merge `knave-de/knave-de.github.io` so `install.sh` consumes the new field.
