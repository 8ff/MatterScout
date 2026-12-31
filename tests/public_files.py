#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Check a proposed MatterScout source tree without publishing or displaying its contents."""

import argparse
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import tomllib


ROOT = Path(__file__).resolve().parents[1]

# Empty fixtures only. Include copies outside state/ and under public source paths.
PRIVATE = {
    ".aws/credentials", ".cargo/credentials.toml", ".codex/config.toml", ".env",
    ".env.local", ".envrc", ".netrc", ".npmrc", ".git-credentials", "id_ed25519",
    "tools/.ssh/config", "tests/.aws/credentials", "keys/private.pem", ".agents/local",
    "state/access.json", "state/updates.json", "state/native/identity.bin", "state/otbr/thread/dataset",
    "state-old/native/node-1.json", "state copy/private", "backup_old/network",
    "backup.2026/identity", "backups/home.tgz", "latest-event.json", "0_abc.data",
    "matterscout-backup.tar.age", "move.AgE",
    "src/native/0_abc-tmp.data", "events.jsonl", "exports/renamed-report.JSON",
    "matterscout-device-report (1).json", "docs/images/setup-label.jpg",
    "docs/images/phone.png", "docs/images/code.WEBP", "docs/images/unreviewed.svg",
    "docs/images/private.pdf", "pairing.JpEg", "label.HEIF", "camera.Heic", "qr.avif",
    "docs/scan.PnG", "dashboard.html", "src/native/debug.log", "src/.env",
    "src/native/trust/other.der", "tests/__pycache__/sample.pyc", "deploy/notices/.env",
    "deploy/notices/LICENSE.key", "tests/virtual-radio/session.pcapng", "deploy/backup/network.tar.gz",
}

# Catch recognizable pasted values even in allowed source files. Keep these
# patterns narrow so the documented placeholders and public PAA roots remain usable.
MARKERS = {
    "gateway credential": rb"(?:mgw[it]?_|gw_browser=)[a-fA-F0-9]{64}",
    "dashboard login code": rb"\b(?!XXXX-XXXX-XXXX\b)[A-HJ-NP-Z2-9]{4}(?:-[A-HJ-NP-Z2-9]{4}){2}\b",
    "bearer credential": rb"(?i)\bauthorization:\s*bearer\s+[a-z0-9_~+./=-]{32,}",
    "URL with credentials": rb"(?i)\bhttps?://[^\s/@:]+:[^\s/@]+@",
    "Matter QR payload": rb"MT:[A-Z0-9.-]{19,}",
    "Slack webhook": rb"hooks\.slack(?:-gov)?\.com/services/[\w-]{8,}/[\w-]{8,}/[\w-]{16,}",
    "private key": rb"-----BEGIN (?:[A-Z0-9 ]+ )?PRIVATE KEY-----",
    "GitHub token": rb"(?:gh[pousr]_[A-Za-z0-9]{36}|github_pat_[A-Za-z0-9_]{80,})",
    "cloud access key": rb"(?:AKIA|ASIA)[A-Z0-9]{16}",
}


def git(*args, cwd=ROOT, data=None):
    return subprocess.check_output(["git", *args], cwd=cwd, input=data)


def paths(data):
    return set(data.decode().split("\0")) - {""}


def matching_files(tree, patterns):
    return {p.relative_to(tree).as_posix() for pattern in patterns
            for p in tree.glob(pattern.lstrip("/")) if p.is_file()}


def check_build_inputs(tree, names):
    # A new Rust subdirectory needs its own inclusion. Some Podman versions
    # skip nested modules when only a recursive wildcard includes them.
    config = (tree / ".containerignore").read_bytes()
    if config != (tree / ".dockerignore").read_bytes():
        raise SystemExit("Podman and Docker build input lists differ.")
    rules = [s for s in config.decode().splitlines() if s and not s.startswith("#")]
    if not rules or rules[0] != "**" or not all(s.startswith("!") for s in rules[1:]):
        raise SystemExit("Use a deny-by-default container context with explicit inclusions.")
    expected = {n for n in names if n.startswith(("src/", "deploy/notices/"))}
    expected.discard("src/native/trust/README.md")
    expected.update({"Containerfile", "Cargo.toml", "Cargo.lock", "get.sh", "LICENSE", "THIRD_PARTY.md",
                     "deploy/image-cli", "deploy/image-entrypoint", "deploy/matter-gw.service",
                     "tools/rust_notices.py", "docs/ubuntu-sources.md"})
    if matching_files(tree, (s[1:] for s in rules[1:])) != expected:
        raise SystemExit("Container inputs differ from the reviewed build sources.")


def snapshot(tree, staged):
    entries = git("ls-files", "--stage", "-z").split(b"\0")
    for entry in filter(None, entries):
        mode, _, stage = entry.partition(b"\t")[0].split()
        if mode not in {b"100644", b"100755"} or stage != b"0":
            raise SystemExit("Resolve conflicts and remove symbolic links or submodules before publishing.")
    if staged:
        # Use the actual index, including its own ignore rules and Cargo manifest.
        git("checkout-index", "--all", f"--prefix={tree}/")
        return paths(git("ls-files", "--cached", "-z"))

    names = paths(git("ls-files", "--cached", "--others", "--exclude-standard", "-z"))
    if paths(git("ls-files", "--cached", "--ignored", "--exclude-per-directory=.gitignore", "-z")):
        raise SystemExit("Tracked files match .gitignore. Review them locally.")
    for name in names:
        source = ROOT / name
        if not source.is_file() or source.resolve() != source:
            raise SystemExit("Missing or linked source. Review local changes or use --staged.")
        dest = tree / name
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, dest)
    return names


def check_tree(tree, names):
    if not {"tests/public_files.py", ".gitignore", "Cargo.toml"} <= names:
        raise SystemExit("Missing publication checks. Include tests/public_files.py and the project metadata.")
    # Isolate the candidate's .gitignore from global rules and .git/info/exclude.
    git("init", "-q", "--template=", "--initial-branch=main", cwd=tree)
    listed = ("\0".join(names | PRIVATE) + "\0").encode()
    ignored = paths(git("-c", "core.excludesFile=/dev/null", "check-ignore",
                        "--no-index", "-z", "--stdin", cwd=tree, data=listed))
    (tree / ".git").rename(tree.parent / "scratch.git")
    if ignored & names:
        raise SystemExit("The proposed tree contains ignored files. Review them locally before publishing.")
    if PRIVATE - ignored:
        raise SystemExit(f"Missing Git exclusions for fixtures: {sorted(PRIVATE - ignored)}")

    for name in PRIVATE:
        path = tree / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.touch(exist_ok=False)

    # The Linux packager uses a containerized Rust toolchain. Enforce the
    # project's restricted include patterns on the host before creating archives.
    include = tomllib.loads((tree / "Cargo.toml").read_text())["package"]["include"]
    if matching_files(tree, include) != names:
        raise SystemExit("Source files and Cargo.toml's public include list disagree. Review the diff locally.")
    check_build_inputs(tree, names)
    for name in names:
        data = (tree / name).read_bytes()
        for kind, marker in MARKERS.items():
            if re.search(marker, data):
                raise SystemExit(f"Possible {kind} in public sources. Check the candidate locally.")


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--staged", action="store_true", help="check the Git index instead of working files")
    cli.add_argument("--git-only", action="store_true", help="skip the offline Cargo invocation")
    args = cli.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        tree = Path(tmp) / "source"
        tree.mkdir()
        names = snapshot(tree, args.staged)
        check_tree(tree, names)
        if not args.git_only:
            listing = subprocess.check_output(
                ["cargo", "package", "--list", "--locked", "--offline"], cwd=tree, text=True
            )
            if set(listing.splitlines()) - {"Cargo.toml.orig"} != names:
                raise SystemExit("Cargo's package contents differ from the proposed source tree.")
    print(f"Checked {len(names)} public files and {len(PRIVATE)} private file exclusions.")


if __name__ == "__main__":
    main()
