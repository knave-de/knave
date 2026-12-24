#!/usr/bin/env python3
"""Tests for scripts/nightly.py (no network)."""

import hashlib
import io
import json
import pathlib
import sys
import tarfile
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import nightly  # noqa: E402

SHA = {name: f"{i:040x}" for i, name in enumerate((nightly.CORE_REPO, *nightly.CONSUMERS), 1)}
VERSIONS = {
    "knave": "0.0.1",
    "xdg-desktop-portal-knave": "0.0.1",
    "knave-settings": "0.0.2",
    "knave-files": "0.0.1",
    "knave-notepad": "0.0.2",
    "knave-welcome": "0.0.2",
}


STABLE_VERSIONS = {
    "knave": "0.0.1",
    "xdg-desktop-portal-knave": "0.0.1",
    "knave-settings": "0.0.2",
    "knave-files": "0.0.1",
    "knave-notepad": "0.0.2",
    "knave-welcome": "0.0.2",
}


def make_plan(previous=None, stable=None, stable_versions=None, versions=None):
    pkg_versions = VERSIONS if versions is None else versions
    consumers = {n: (SHA[n], pkg_versions[n]) for n in nightly.CONSUMERS}
    return nightly.build_plan(
        SHA["knave"],
        pkg_versions["knave"],
        consumers,
        "20261220",
        7,
        previous,
        stable,
        STABLE_VERSIONS if stable_versions is None else stable_versions,
    )


class PlanTests(unittest.TestCase):
    def test_versions_and_release_version(self):
        plan = make_plan()
        self.assertEqual(plan["release_version"], "0.0.2-nightly.20261220.7")
        self.assertEqual(plan["release_tag"], "v0.0.2-nightly.20261220.7")
        self.assertEqual(plan["knave_core"], "v0.0.2-nightly.20261220.7")
        self.assertEqual(plan["components"]["knave"]["cargo_version"], "0.0.1")
        self.assertEqual(
            plan["components"]["knave-settings"]["version"], "0.0.3-nightly.20261220.7"
        )
        self.assertEqual(
            plan["components"]["knave-files"]["version"], "0.0.2-nightly.20261220.7"
        )

    def test_nightly_base_version_rules(self):
        self.assertEqual(nightly.nightly_base_version("0.0.1", None), "0.0.1")
        self.assertEqual(nightly.nightly_base_version("0.0.1", "0.0.1"), "0.0.2")
        self.assertEqual(nightly.nightly_base_version("0.0.2", "0.0.2"), "0.0.3")
        self.assertEqual(nightly.nightly_base_version("0.1.0", "0.0.1"), "0.1.0")
        self.assertEqual(nightly.nightly_base_version("0.0.1", "0.0.4"), "0.0.5")

    def test_expected_assets(self):
        assets = nightly.expected_assets(make_plan())
        self.assertEqual(len(assets), 8)
        self.assertIn("knave-v0.0.2-nightly.20261220.7-linux-x86_64-debian.tar.gz", assets)
        self.assertIn(
            "knave-welcome-v0.0.3-nightly.20261220.7-linux-x86_64.tar.gz", assets
        )

    def test_skip_rules(self):
        commits = {n: SHA[n] for n in SHA}
        self.assertFalse(make_plan()["skippable"])
        self.assertTrue(make_plan(previous=commits)["skippable"])
        self.assertTrue(make_plan(stable=commits)["skippable"])
        # Mixed per repo: some match the last nightly, the rest the stable tag.
        names = list(SHA)
        previous = {n: SHA[n] for n in names[:3]}
        stable = {n: SHA[n] for n in names[3:]}
        self.assertTrue(make_plan(previous=previous, stable=stable)["skippable"])
        # One repo moved past both: build.
        stable.pop(names[-1])
        self.assertFalse(make_plan(previous=previous, stable=stable)["skippable"])
        # A moved repo is not covered by an older nightly commit alone.
        previous["knave"] = "f" * 40
        self.assertFalse(make_plan(previous=previous, stable={})["skippable"])

    def test_body_round_trip(self):
        plan = make_plan()
        self.assertEqual(
            nightly.parse_body(nightly.render_body(plan)),
            {n: SHA[n] for n in SHA},
        )

    def test_body_with_commit_history_keeps_parse_body_intact(self):
        previous = {n: "a" * 40 for n in SHA}
        previous["knave-settings"] = SHA["knave-settings"]
        plan = make_plan(previous=previous, stable={n: "b" * 40 for n in SHA})
        history = {
            "knave": {
                "base": previous["knave"],
                "head": SHA["knave"],
                "label": "previous nightly",
                "status": "ahead",
                "total_commits": 2,
                "commits": [
                    ("1234567", "feat: newest"),
                    ("89abcde", "fix: earlier"),
                ],
            },
            "knave-settings": {
                "base": previous["knave-settings"],
                "head": SHA["knave-settings"],
                "label": "previous nightly",
                "status": "identical",
                "total_commits": 0,
                "commits": [],
            },
            "knave-files": {
                "base": previous["knave-files"],
                "head": SHA["knave-files"],
                "label": "previous nightly",
                "error": "HTTP 502",
            },
        }
        body = nightly.render_body(plan, history=history)
        self.assertEqual(nightly.parse_body(body), {n: SHA[n] for n in SHA})
        self.assertIn("## Commit history", body)
        self.assertIn("### knave\n", body)
        self.assertIn("(2 commits since previous nightly)", body)
        self.assertIn("- `1234567` feat: newest", body)
        self.assertIn("### knave-settings\nNo new commits since previous nightly.", body)
        self.assertIn("Commit history unavailable (HTTP 502)", body)

    def test_commit_range_selection_prefers_previous_nightly(self):
        prev = {n: "1" * 40 for n in SHA}
        prev.pop("knave-welcome")
        stable = {n: "2" * 40 for n in SHA}
        plan = make_plan(previous=prev, stable=stable)
        self.assertEqual(
            nightly.commit_range_for_component(plan, "knave"),
            ("1" * 40, "previous nightly"),
        )
        self.assertEqual(
            nightly.commit_range_for_component(plan, "knave-welcome"),
            ("2" * 40, "v0.0.2"),
        )

    def test_latest_stable_release_and_commit(self):
        out = "\n".join(
            [
                f"{'a' * 40}\trefs/tags/v0.0.9",
                f"{'b' * 40}\trefs/tags/v0.0.10",
                f"{'c' * 40}\trefs/tags/v0.0.10^{{}}",
                f"{'d' * 40}\trefs/tags/v0.0.11-nightly.20261220.1",
                f"{'e' * 40}\trefs/tags/nightly",
            ]
        )
        self.assertEqual(nightly.latest_stable_release(out), ("0.0.10", "c" * 40))
        self.assertEqual(nightly.latest_stable_commit(out), "c" * 40)
        self.assertIsNone(nightly.latest_stable_commit(""))


class PinTests(unittest.TestCase):
    rev = "1" * 40

    def test_pin_rewrites_tag_or_rev_only_on_knave_git_lines(self):
        old_rev = "2" * 40
        text = (
            '[dependencies]\n'
            'knave-config = { git = "https://github.com/knave-de/knave.git", tag = "v0.0.1" }\n'
            'knave-portal-api = { git = "https://github.com/knave-de/knave.git", tag = "v0.0.1", features = ["client"] }\n'
            f'knave-apps = {{ git = "https://github.com/knave-de/knave.git", rev = "{old_rev}" }}\n'
            'other = { git = "https://github.com/someone/else.git", tag = "v1.0.0" }\n'
            f'other-rev = {{ git = "https://github.com/someone/else.git", rev = "{old_rev}" }}\n'
            'serde = "1"\n'
        )
        out, count = nightly.pin_manifest_text(text, self.rev)
        self.assertEqual(count, 3)
        self.assertIn(f'git = "https://github.com/knave-de/knave.git", rev = "{self.rev}" }}', out)
        self.assertIn(f'rev = "{self.rev}", features = ["client"]', out)
        self.assertIn('tag = "v1.0.0"', out)
        self.assertIn(f'rev = "{old_rev}" }}', out)
        self.assertNotIn('tag = "v0.0.1"', out)
        self.assertNotIn(old_rev, out.split("knave-apps")[1].splitlines()[0])

    def test_pin_refuses_an_untagged_knave_dependency(self):
        with self.assertRaises(nightly.NightlyError):
            nightly.pin_manifest_text(
                'knave-config = { git = "https://github.com/knave-de/knave.git" }\n', self.rev
            )

    def test_pin_refuses_a_knave_dependency_with_both_tag_and_rev(self):
        with self.assertRaises(nightly.NightlyError):
            nightly.pin_manifest_text(
                'knave-config = { git = "https://github.com/knave-de/knave.git", '
                f'tag = "v0.0.1", rev = "{"2" * 40}" }}\n',
                self.rev,
            )

    def test_check_lock(self):
        lock = (
            '[[package]]\nname = "knave-config"\nversion = "0.0.1"\n'
            f'source = "git+https://github.com/knave-de/knave.git?rev={self.rev}#{self.rev}"\n\n'
            '[[package]]\nname = "serde"\nversion = "1.0.0"\n'
            'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
        )
        self.assertEqual(nightly.check_lock_text(lock, self.rev), ["knave-config"])
        with self.assertRaises(nightly.NightlyError):
            nightly.check_lock_text(lock.replace("rev=", "tag=v0.0.1&x="), self.rev)
        with self.assertRaises(nightly.NightlyError):
            nightly.check_lock_text(lock, "2" * 40)


def write_archive(directory, plan, name, **overrides):
    components = plan["components"]
    component = components[name]
    asset = None
    for candidate in nightly.expected_assets(plan):
        if candidate.startswith(f"{name}-v{component['version']}-linux-x86_64"):
            asset = candidate
    stem = asset[: -len(".tar.gz")]
    distro = stem.rsplit("-", 1)[1] if name == "knave" else "any"
    info = {
        "name": name,
        "version": component["version"],
        "tag": plan["release_tag"],
        "commit": component["commit"],
        "knave_core": plan["knave_core"],
        "knave_ui": "0.0.3",
        "target": "x86_64-unknown-linux-gnu",
        "distro": distro,
        "distro_version": "rolling" if distro == "arch" else "any" if distro == "any" else "13",
    }
    info.update(overrides)
    with tarfile.open(directory / asset, "w:gz") as tar:
        for member, data in (
            ("install.sh", b"#!/bin/sh\n"),
            ("BUILDINFO", "".join(f"{k}={v}\n" for k, v in info.items()).encode()),
        ):
            entry = tarfile.TarInfo(f"{stem}/{member}")
            entry.size = len(data)
            tar.addfile(entry, io.BytesIO(data))
    return asset


class AssembleTests(unittest.TestCase):
    def run_assemble(self, directory, plan, time="2026-12-20T00:12:34Z"):
        plan_file = directory / "plan.json"
        plan_file.write_text(json.dumps(plan))
        return nightly.main(["assemble", "--plan", str(plan_file), "--dir", str(directory), "--time", time])

    def test_manifest_and_checksums(self):
        plan = make_plan()
        with tempfile.TemporaryDirectory() as tmp:
            directory = pathlib.Path(tmp)
            # knave's three distro archives share a name stem, so write each once.
            for distro in nightly.DISTROS:
                v = plan["components"]["knave"]["version"]
                stem = f"knave-v{v}-linux-x86_64-{distro}"
                info = {
                    "name": "knave", "version": v, "tag": plan["release_tag"],
                    "commit": SHA["knave"], "knave_core": plan["knave_core"],
                    "knave_ui": "0.0.3", "target": "x86_64-unknown-linux-gnu",
                    "distro": distro, "distro_version": "rolling" if distro == "arch" else "1",
                }
                with tarfile.open(directory / f"{stem}.tar.gz", "w:gz") as tar:
                    for member, data in (
                        ("install.sh", b"#!/bin/sh\n"),
                        ("BUILDINFO", "".join(f"{k}={x}\n" for k, x in info.items()).encode()),
                    ):
                        entry = tarfile.TarInfo(f"{stem}/{member}")
                        entry.size = len(data)
                        tar.addfile(entry, io.BytesIO(data))
            for name in nightly.CONSUMERS:
                write_archive(directory, plan, name, **({"knave_core": "none"} if name == "knave-files" else {}))
            self.assertEqual(self.run_assemble(directory, plan), 0)

            self.assertEqual(
                (directory / "nightly.toml").read_text(),
                "[release]\n"
                'version = "0.0.2-nightly.20261220.7"\n'
                'tag = "v0.0.2-nightly.20261220.7"\n'
                'date = "2026-12-20T00:12:34Z"\n'
                "\n"
                "[components]\n"
                'knave = "0.0.2-nightly.20261220.7"\n'
                'xdg-desktop-portal-knave = "0.0.2-nightly.20261220.7"\n'
                'knave-settings = "0.0.3-nightly.20261220.7"\n'
                'knave-files = "0.0.2-nightly.20261220.7"\n'
                'knave-notepad = "0.0.3-nightly.20261220.7"\n'
                'knave-welcome = "0.0.3-nightly.20261220.7"\n',
            )
            sums = (directory / "SHA256SUMS.txt").read_text().splitlines()
            self.assertEqual(len(sums), 8)
            for line in sums:
                digest, asset = line.split("  ")
                self.assertEqual(digest, hashlib.sha256((directory / asset).read_bytes()).hexdigest())
            self.assertEqual(sorted(a for _, a in (l.split("  ") for l in sums)), sorted(nightly.expected_assets(plan)))

    def test_rejects_wrong_commit_and_missing_tarball(self):
        plan = make_plan()
        with tempfile.TemporaryDirectory() as tmp:
            directory = pathlib.Path(tmp)
            for name in nightly.CONSUMERS:
                write_archive(directory, plan, name, **({"commit": "9" * 40} if name == "knave-notepad" else {}))
            self.assertEqual(self.run_assemble(directory, plan), 1)  # knave tarballs missing

    def test_rejects_bad_time(self):
        with self.assertRaises(nightly.NightlyError):
            nightly.render_manifest(make_plan(), "2026-12-20 00:12:34")

    def test_rejects_foreign_knave_core(self):
        plan = make_plan()
        with tempfile.TemporaryDirectory() as tmp:
            directory = pathlib.Path(tmp)
            archive = write_archive(directory, plan, "knave-settings", knave_core="v0.0.1")
            with self.assertRaises(nightly.NightlyError):
                nightly.verify_archive(directory / archive, plan)


if __name__ == "__main__":
    unittest.main()
