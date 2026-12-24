#!/usr/bin/env python3
"""Helpers for .github/workflows/nightly.yml, the coordinated Knave nightly.

Subcommands (all print machine-readable output on stdout, errors on stderr):

  plan      resolve every component's commit and nightly version, and decide
            whether a scheduled run can be skipped (see `build_plan`)
  body      render the release notes recorded on the nightly release
  pin       rewrite knave-de/knave `tag` or `rev` dependencies to `rev`
            in a consumer checkout (CI-local; never committed)
  check-lock  prove a consumer's Cargo.lock resolves knave-* crates to one rev
  lock-crates  list the knave-* crates a consumer takes from knave-de/knave
  assemble  verify the tarball set and write SHA256SUMS.txt and nightly.toml

The nightly.toml and tarball/BUILDINFO shapes are a contract read by the
website installer (public/install.sh in knave-de/knave-de.github.io).
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import pathlib
import re
import subprocess
import sys
import tarfile
import tomllib
import urllib.error
import urllib.request

ORG = "knave-de"
CORE_REPO = "knave"
DISTROS = ("arch", "fedora", "debian")
# Order is the order of the [components] table in nightly.toml.
CONSUMERS = (
    "xdg-desktop-portal-knave",
    "knave-settings",
    "knave-files",
    "knave-notepad",
    "knave-welcome",
)
BUILDINFO_KEYS = (
    "name",
    "version",
    "tag",
    "commit",
    "knave_core",
    "knave_ui",
    "target",
    "distro",
    "distro_version",
)
NIGHTLY_TAG = "nightly"
SHA_RE = re.compile(r"^[0-9a-f]{40}$")
STABLE_RE = re.compile(r"^(\d+)\.(\d+)\.(\d+)$")
DATE_RE = re.compile(r"^[0-9]{8}$")
TIME_RE = re.compile(r"^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$")
BODY_LINE_RE = re.compile(r"^- ([A-Za-z0-9._-]+): ([0-9a-f]{40})$", re.MULTILINE)
MAX_COMMITS_PER_REPO = 100


class NightlyError(Exception):
    pass


# --------------------------------------------------------------------- plan


def parse_stable_version(version: str) -> tuple[int, int, int]:
    match = STABLE_RE.fullmatch(version)
    if match is None:
        raise NightlyError(f"version must be X.Y.Z: {version!r}")
    return tuple(int(part) for part in match.groups())


def nightly_base_version(cargo_version: str, latest_stable: str | None) -> str:
    """Use the next patch after the latest stable tag when Cargo.toml is not ahead."""
    cargo_tuple = parse_stable_version(cargo_version)
    if latest_stable is None:
        return cargo_version
    stable_tuple = parse_stable_version(latest_stable)
    if cargo_tuple <= stable_tuple:
        return f"{stable_tuple[0]}.{stable_tuple[1]}.{stable_tuple[2] + 1}"
    return cargo_version


def nightly_version(
    cargo_version: str, date: str, run_number: int, latest_stable: str | None = None
) -> str:
    base = nightly_base_version(cargo_version, latest_stable)
    return f"{base}-nightly.{date}.{run_number}"


def build_plan(
    knave_sha: str,
    knave_cargo_version: str,
    consumers: dict[str, tuple[str, str]],
    date: str,
    run_number: int,
    previous_commits: dict[str, str] | None = None,
    stable_commits: dict[str, str] | None = None,
    stable_versions: dict[str, str] | None = None,
) -> dict:
    """consumers maps name -> (master commit, cargo version).

    `skippable` is true when, for every component, master is the commit already
    recorded in the current nightly or the commit of the latest stable tag. A
    nightly rebuilt from exactly the released commits would otherwise look
    newer than the stable release to the installer.
    """
    if not SHA_RE.match(knave_sha):
        raise NightlyError(f"knave commit is not a full sha: {knave_sha!r}")
    if not DATE_RE.match(date):
        raise NightlyError(f"date must be YYYYMMDD: {date!r}")
    if run_number < 1:
        raise NightlyError("run number must be positive")
    if set(consumers) != set(CONSUMERS):
        raise NightlyError(f"expected consumers {CONSUMERS}, got {tuple(consumers)}")

    stable_versions = stable_versions or {}
    components = {
        CORE_REPO: {
            "name": CORE_REPO,
            "repo": f"{ORG}/{CORE_REPO}",
            "commit": knave_sha,
            "cargo_version": knave_cargo_version,
            "version": nightly_version(
                knave_cargo_version, date, run_number, stable_versions.get(CORE_REPO)
            ),
        }
    }
    for name in CONSUMERS:
        sha, cargo_version = consumers[name]
        if not SHA_RE.match(sha):
            raise NightlyError(f"{name} commit is not a full sha: {sha!r}")
        components[name] = {
            "name": name,
            "repo": f"{ORG}/{name}",
            "commit": sha,
            "cargo_version": cargo_version,
            "version": nightly_version(
                cargo_version, date, run_number, stable_versions.get(name)
            ),
        }
    previous_commits = previous_commits or {}
    stable_commits = stable_commits or {}
    skippable = all(
        c["commit"] in (previous_commits.get(name), stable_commits.get(name))
        for name, c in components.items()
    )
    return {
        # The release is versioned as knave itself.
        "release_version": components[CORE_REPO]["version"],
        "release_tag": f"v{components[CORE_REPO]['version']}",
        "date": date,
        "run_number": run_number,
        "knave_core": f"v{components[CORE_REPO]['version']}",
        "skippable": skippable,
        "previous_commits": {
            name: previous_commits[name]
            for name in (CORE_REPO, *CONSUMERS)
            if name in previous_commits
        },
        "stable_commits": {
            name: stable_commits[name]
            for name in (CORE_REPO, *CONSUMERS)
            if name in stable_commits
        },
        "stable_versions": {
            name: stable_versions[name]
            for name in (CORE_REPO, *CONSUMERS)
            if name in stable_versions
        },
        "components": components,
        # Consumer build matrix; knave itself has its own per-distro matrix.
        "consumers": [components[name] for name in CONSUMERS],
    }


def expected_assets(plan: dict) -> list[str]:
    components = plan["components"]
    assets = [
        f"knave-v{components[CORE_REPO]['version']}-linux-x86_64-{distro}.tar.gz"
        for distro in DISTROS
    ]
    assets += [
        f"{name}-v{components[name]['version']}-linux-x86_64.tar.gz"
        for name in CONSUMERS
    ]
    return assets


def fetch_branch_sha(name: str, branch: str = "master") -> str:
    out = subprocess.check_output(
        ["git", "ls-remote", f"https://github.com/{ORG}/{name}.git", f"refs/heads/{branch}"],
        text=True,
    )
    sha = out.split("\t", 1)[0].strip()
    if not SHA_RE.match(sha):
        raise NightlyError(f"cannot resolve {name} {branch}: {out!r}")
    return sha


def fetch_cargo_version(name: str, sha: str) -> str:
    url = f"https://raw.githubusercontent.com/{ORG}/{name}/{sha}/Cargo.toml"
    with urllib.request.urlopen(url, timeout=30) as response:  # noqa: S310 (https)
        manifest = tomllib.loads(response.read().decode())
    return manifest["package"]["version"]


def local_workspace_version(root: pathlib.Path) -> str:
    manifest = tomllib.loads((root / "Cargo.toml").read_text())
    return manifest["workspace"]["package"]["version"]


def fetch_stable_release(name: str) -> tuple[str, str] | None:
    """(version, commit) of the highest vX.Y.Z tag, or None when none exists."""
    out = subprocess.check_output(
        ["git", "ls-remote", "--tags", f"https://github.com/{ORG}/{name}.git", "refs/tags/v*"],
        text=True,
    )
    return latest_stable_release(out)


def latest_stable_release(ls_remote_output: str) -> tuple[str, str] | None:
    best: tuple[tuple[int, int, int], str, str] | None = None
    peeled: dict[str, str] = {}
    direct: dict[str, str] = {}
    for line in ls_remote_output.splitlines():
        sha, _, ref = line.partition("\t")
        tag = ref.removeprefix("refs/tags/")
        if tag.endswith("^{}"):
            peeled[tag[:-3]] = sha
        else:
            direct[tag] = sha
    for tag, sha in direct.items():
        match = re.fullmatch(r"v(\d+)\.(\d+)\.(\d+)", tag)
        if match is None:
            continue
        version = tag[1:]
        key = tuple(int(part) for part in match.groups())
        # An annotated tag lists the tag object; `^{}` is the commit it points at.
        if best is None or key > best[0]:
            best = (key, version, peeled.get(tag, sha))
    return (best[1], best[2]) if best else None


def latest_stable_commit(ls_remote_output: str) -> str | None:
    found = latest_stable_release(ls_remote_output)
    return found[1] if found else None


def parse_body(body: str) -> dict[str, str]:
    return dict(BODY_LINE_RE.findall(body))


def commit_range_for_component(plan: dict, name: str) -> tuple[str | None, str]:
    """Return (base_commit, human_label) for comparing a component's history."""
    previous = plan.get("previous_commits", {})
    if name in previous:
        return previous[name], "previous nightly"
    stable = plan.get("stable_commits", {})
    if name in stable:
        stable_version = plan.get("stable_versions", {}).get(name)
        label = f"v{stable_version}" if stable_version else "latest stable"
        return stable[name], label
    return None, ""


def fetch_compare_commits(
    repo: str,
    base: str,
    head: str,
    token: str | None = None,
    limit: int = MAX_COMMITS_PER_REPO,
) -> dict:
    """Fetch commit subjects between base and head via the GitHub compare API."""
    if base == head:
        return {"base": base, "head": head, "status": "identical", "total_commits": 0, "commits": []}
    url = f"https://api.github.com/repos/{ORG}/{repo}/compare/{base}...{head}"
    headers = {
        "Accept": "application/vnd.github+json",
        "User-Agent": "knave-nightly-release",
    }
    if token:
        headers["Authorization"] = f"Bearer {token}"
    request = urllib.request.Request(url, headers=headers)
    try:
        with urllib.request.urlopen(request, timeout=30) as response:  # noqa: S310 (https)
            data = json.loads(response.read().decode())
    except (urllib.error.URLError, TimeoutError, ValueError) as exc:
        return {"base": base, "head": head, "error": str(exc)}
    raw_commits = list(reversed(data.get("commits", [])))
    commits = []
    for item in raw_commits[:limit]:
        sha = str(item.get("sha", ""))[:7]
        message = str(item.get("commit", {}).get("message", "")).splitlines()
        subject = message[0].strip() if message else ""
        if sha:
            commits.append((sha, subject))
    return {
        "base": base,
        "head": head,
        "status": str(data.get("status", "")),
        "total_commits": int(data.get("total_commits", len(raw_commits))),
        "commits": commits,
    }


def collect_commit_history(plan: dict, token: str | None = None) -> dict[str, dict]:
    history = {}
    for name in (CORE_REPO, *CONSUMERS):
        base, label = commit_range_for_component(plan, name)
        head = plan["components"][name]["commit"]
        if base is None:
            history[name] = {"base": None, "head": head, "label": label}
            continue
        entry = fetch_compare_commits(name, base, head, token=token)
        entry["label"] = label
        history[name] = entry
    return history


def render_commit_history(plan: dict, history: dict[str, dict]) -> list[str]:
    lines = ["", "## Commit history"]
    for name in (CORE_REPO, *CONSUMERS):
        entry = history.get(name)
        if not entry:
            continue
        lines.extend(["", f"### {name}"])
        base = entry.get("base")
        head = entry.get("head") or plan["components"][name]["commit"]
        label = entry.get("label") or "previous release"
        if not base:
            lines.append("No previous release to compare.")
            continue
        compare_url = f"https://github.com/{ORG}/{name}/compare/{base}...{head}"
        if "error" in entry:
            lines.append(
                f"Commit history unavailable ({entry['error']}) — [compare]({compare_url})"
            )
            continue
        commits = entry.get("commits", [])
        total = int(entry.get("total_commits", len(commits)))
        if base == head or (total == 0 and not commits):
            lines.append(f"No new commits since {label}.")
            continue
        noun = "commit" if total == 1 else "commits"
        status = entry.get("status", "")
        note = f", {status}" if status in {"diverged", "behind"} else ""
        lines.append(
            f"`{base[:7]}...{head[:7]}` ({total} {noun} since {label}{note}) — "
            f"[compare]({compare_url})"
        )
        if commits:
            lines.append("")
            for sha, subject in commits:
                lines.append(f"- `{sha}` {subject}")
        remaining = total - len(commits)
        if remaining > 0:
            lines.append(f"- …and {remaining} more commit(s) — see [compare]({compare_url})")
    return lines


def render_body(plan: dict, history: dict[str, dict] | None = None) -> str:
    lines = [
        f"Coordinated Knave nightly `{plan['release_version']}`.",
        "",
        "Every component below was built against the same knave commit. "
        "Install it with the website installer; do not mix assets from "
        "different nightlies.",
        "",
        "Built from:",
        "",
    ]
    for name in (CORE_REPO, *CONSUMERS):
        lines.append(f"- {name}: {plan['components'][name]['commit']}")
    if history is not None:
        lines.extend(render_commit_history(plan, history))
    return "\n".join(lines) + "\n"


def cmd_plan(args: argparse.Namespace) -> None:
    root = pathlib.Path(args.knave_root).resolve()
    previous = None
    if args.previous_body and pathlib.Path(args.previous_body).is_file():
        previous = parse_body(pathlib.Path(args.previous_body).read_text())
    consumers = {}
    stable = {}
    stable_versions = {}
    # Dry runs may build a consumer branch instead of master, e.g. to test an
    # unmerged change: --ref knave-settings=feat/x
    branches = {}
    for item in args.ref:
        name, _, branch = item.partition("=")
        if name not in CONSUMERS or not branch:
            raise NightlyError(f"--ref expects <consumer>=<branch>, got {item!r}")
        branches[name] = branch
    for name in CONSUMERS:
        sha = fetch_branch_sha(name, branches.get(name, "master"))
        consumers[name] = (sha, fetch_cargo_version(name, sha))
    for name in (CORE_REPO, *CONSUMERS):
        found = fetch_stable_release(name)
        if found:
            stable_versions[name], stable[name] = found
    plan = build_plan(
        args.knave_sha,
        local_workspace_version(root),
        consumers,
        args.date,
        args.run_number,
        previous,
        stable,
        stable_versions,
    )
    json.dump(plan, sys.stdout, indent=2)
    print()


def cmd_body(args: argparse.Namespace) -> None:
    plan = json.loads(pathlib.Path(args.plan).read_text())
    history = None
    if args.fetch_commits:
        token = os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN") or None
        history = collect_commit_history(plan, token=token)
    sys.stdout.write(render_body(plan, history=history))


# ---------------------------------------------------------------- pin / lock

KNAVE_GIT_RE = re.compile(r'git\s*=\s*"https://github\.com/knave-de/knave(?:\.git)?"')
PIN_RE = re.compile(r'\b(?:tag|rev)\s*=\s*"[^"]*"')


def pin_manifest_text(text: str, rev: str, origin: str = "Cargo.toml") -> tuple[str, int]:
    """Replace a `tag` or `rev` pin with `rev = ".."` on knave-de/knave dependency lines."""
    count = 0
    out = []
    for number, line in enumerate(text.splitlines(keepends=True), 1):
        if KNAVE_GIT_RE.search(line) and not line.lstrip().startswith("#"):
            line, n = PIN_RE.subn(f'rev = "{rev}"', line)
            if n != 1:
                raise NightlyError(
                    f"{origin}:{number}: knave git dependency must be a one-line "
                    "table with a tag or rev pin"
                )
            count += 1
        out.append(line)
    return "".join(out), count


def cmd_pin(args: argparse.Namespace) -> None:
    if not SHA_RE.match(args.rev):
        raise NightlyError(f"rev is not a full sha: {args.rev!r}")
    root = pathlib.Path(args.checkout)
    total = 0
    for manifest in sorted(root.rglob("Cargo.toml")):
        relative = manifest.relative_to(root)
        if relative.parts[0] in {"target", ".git"}:
            continue
        text, count = pin_manifest_text(manifest.read_text(), args.rev, str(relative))
        if count:
            manifest.write_text(text)
            total += count
    print(total)


def check_lock_text(text: str, rev: str) -> list[str]:
    """Return the knave-* crates that resolve to knave-de/knave at `rev`."""
    source_re = re.compile(
        r"^git\+https://github\.com/knave-de/knave(?:\.git)?\?rev=([0-9a-f]{40})#([0-9a-f]{40})$"
    )
    core_re = re.compile(r"^git\+https://github\.com/knave-de/knave(?:\.git)?[?#]")
    crates = []
    for package in tomllib.loads(text).get("package", []):
        source = package.get("source", "")
        if not core_re.match(source):
            continue
        match = source_re.match(source)
        if match is None or match.group(1) != rev or match.group(2) != rev:
            raise NightlyError(
                f"{package['name']} resolves to {source!r}, expected rev {rev}"
            )
        crates.append(package["name"])
    return crates


def cmd_lock_crates(args: argparse.Namespace) -> None:
    lock = tomllib.loads((pathlib.Path(args.checkout) / "Cargo.lock").read_text())
    core_re = re.compile(r"^git\+https://github\.com/knave-de/knave(?:\.git)?[?#]")
    names = sorted(
        {p["name"] for p in lock.get("package", []) if core_re.match(p.get("source", ""))}
    )
    print("\n".join(names))


def cmd_check_lock(args: argparse.Namespace) -> None:
    lock = pathlib.Path(args.checkout) / "Cargo.lock"
    crates = check_lock_text(lock.read_text(), args.rev)
    print(len(crates))


# ----------------------------------------------------------------- assemble


def read_buildinfo(archive: pathlib.Path) -> tuple[str, dict[str, str], list[str]]:
    """Return (top directory, ordered BUILDINFO mapping, key order)."""
    with tarfile.open(archive, "r:gz") as tar:
        names = tar.getnames()
        tops = {name.split("/", 1)[0] for name in names}
        if len(tops) != 1:
            raise NightlyError(f"{archive.name}: expected one top directory, found {sorted(tops)}")
        top = next(iter(tops))
        for required in (f"{top}/install.sh", f"{top}/BUILDINFO"):
            if required not in names:
                raise NightlyError(f"{archive.name}: missing {required}")
        member = tar.extractfile(f"{top}/BUILDINFO")
        assert member is not None
        raw = member.read().decode()
    pairs = [line.split("=", 1) for line in raw.splitlines() if line]
    if any(len(pair) != 2 for pair in pairs):
        raise NightlyError(f"{archive.name}: malformed BUILDINFO")
    return top, dict(pairs), [key for key, _ in pairs]


def verify_archive(archive: pathlib.Path, plan: dict) -> dict[str, str]:
    stem = archive.name[: -len(".tar.gz")]
    components = plan["components"]
    matches = [
        c for c in components.values() if stem.startswith(f"{c['name']}-v{c['version']}-linux-x86_64")
    ]
    # knave-files vs knave: prefer the longest name so `knave-` never shadows.
    matches.sort(key=lambda c: len(c["name"]), reverse=True)
    if not matches:
        raise NightlyError(f"{archive.name} does not belong to this nightly")
    component = matches[0]
    top, info, keys = read_buildinfo(archive)
    problems = []
    if top != stem:
        problems.append(f"top directory {top!r} != {stem!r}")
    if tuple(keys) != BUILDINFO_KEYS:
        problems.append(f"BUILDINFO keys are {keys}")
    expect = {
        "name": component["name"],
        "version": component["version"],
        "tag": plan["release_tag"],
        "commit": component["commit"],
        "target": "x86_64-unknown-linux-gnu",
    }
    for key, value in expect.items():
        if info.get(key) != value:
            problems.append(f"{key}={info.get(key)!r}, expected {value!r}")
    if component["name"] == CORE_REPO:
        distro = stem.rsplit("-", 1)[1]
        if distro not in DISTROS or info.get("distro") != distro:
            problems.append(f"distro={info.get('distro')!r}, archive says {distro!r}")
        if info.get("knave_core") != plan["knave_core"]:
            problems.append(f"knave_core={info.get('knave_core')!r}, expected {plan['knave_core']!r}")
    else:
        if info.get("distro") != "any" or info.get("distro_version") != "any":
            problems.append("consumer must be distro=any distro_version=any")
        # `none` is honest for a component that has no knave-de/knave crates.
        if info.get("knave_core") not in {plan["knave_core"], "none"}:
            problems.append(f"knave_core={info.get('knave_core')!r}, expected {plan['knave_core']!r} or none")
    if not info.get("distro_version"):
        problems.append("distro_version is empty")
    if problems:
        raise NightlyError(f"{archive.name}: " + "; ".join(problems))
    return info


def render_manifest(plan: dict, built_at: str) -> str:
    if not TIME_RE.match(built_at):
        raise NightlyError(f"time must be RFC3339 UTC with seconds and Z: {built_at!r}")
    lines = [
        "[release]",
        f'version = "{plan["release_version"]}"',
        f'tag = "{plan["release_tag"]}"',
        f'date = "{built_at}"',
        "",
        "[components]",
    ]
    for name in (CORE_REPO, *CONSUMERS):
        lines.append(f'{name} = "{plan["components"][name]["version"]}"')
    return "\n".join(lines) + "\n"


def cmd_assemble(args: argparse.Namespace) -> None:
    plan = json.loads(pathlib.Path(args.plan).read_text())
    directory = pathlib.Path(args.dir)
    expected = sorted(expected_assets(plan))
    present = sorted(p.name for p in directory.glob("*.tar.gz"))
    if present != expected:
        raise NightlyError(
            "tarball set differs from the plan:\n"
            f"  missing: {sorted(set(expected) - set(present))}\n"
            f"  unexpected: {sorted(set(present) - set(expected))}"
        )
    infos = [verify_archive(directory / name, plan) for name in expected]
    # The installer rejects sets built against different knave-ui versions.
    ui = {i["knave_ui"] for i in infos if i["knave_ui"] != "none"}
    if len(ui) > 1:
        raise NightlyError(f"components disagree on knave-ui: {sorted(ui)}")

    sums = "".join(
        f"{hashlib.sha256((directory / name).read_bytes()).hexdigest()}  {name}\n"
        for name in expected
    )
    (directory / "SHA256SUMS.txt").write_text(sums)
    (directory / "nightly.toml").write_text(render_manifest(plan, args.time))
    print(f"verified {len(expected)} tarballs; knave-ui {', '.join(sorted(ui)) or 'none'}", file=sys.stderr)


# --------------------------------------------------------------------- main


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="command", required=True)

    plan = sub.add_parser("plan")
    plan.add_argument("--knave-root", default=".")
    plan.add_argument("--knave-sha", required=True)
    plan.add_argument("--date", required=True)
    plan.add_argument("--run-number", required=True, type=int)
    plan.add_argument("--previous-body", help="release notes of the last nightly")
    plan.add_argument("--ref", action="append", default=[], metavar="NAME=BRANCH")
    plan.set_defaults(func=cmd_plan)

    body = sub.add_parser("body")
    body.add_argument("plan")
    body.add_argument(
        "--fetch-commits",
        action="store_true",
        help="append repo-wise commit history fetched from GitHub compare API",
    )
    body.set_defaults(func=cmd_body)

    pin = sub.add_parser("pin")
    pin.add_argument("checkout")
    pin.add_argument("rev")
    pin.set_defaults(func=cmd_pin)

    lock = sub.add_parser("check-lock")
    lock.add_argument("checkout")
    lock.add_argument("rev")
    lock.set_defaults(func=cmd_check_lock)

    crates = sub.add_parser("lock-crates")
    crates.add_argument("checkout")
    crates.set_defaults(func=cmd_lock_crates)

    assemble = sub.add_parser("assemble")
    assemble.add_argument("--plan", required=True)
    assemble.add_argument("--dir", required=True)
    assemble.add_argument("--time", required=True)
    assemble.set_defaults(func=cmd_assemble)

    args = parser.parse_args(argv)
    try:
        args.func(args)
    except NightlyError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
