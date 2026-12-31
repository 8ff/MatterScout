#!/usr/bin/env python3
"""Collect Linux release notices from Cargo's locked, offline registry cache."""

import argparse
from collections import Counter
import hashlib
import io
import json
from pathlib import Path, PurePosixPath
import re
import subprocess
import sys
import tarfile
from tempfile import TemporaryDirectory
import tomllib
from zipfile import ZipFile, ZipInfo


PROJECT = Path(__file__).resolve().parents[1]
TARGET = next(line.removeprefix("host: ") for line in
              subprocess.check_output(["rustc", "-vV"], text=True).splitlines()
              if line.startswith("host: "))
if TARGET not in {"x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"}:
    sys.exit("Use a native Linux amd64 or arm64 Rust toolchain.")
REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"
LEGAL = re.compile(
    r"^(?:licen[cs]es?|copying|copyright|notices?|unlicense|authors|credits|patents?|"
    r"attributions?|third[ _-]?part(?:y|ies))(?:$|[-_. ])", re.I
)
COPYRIGHT = re.compile(
    r"^[/*#; \t]*(Copyright\s+(?:\(c\)|©|\d|Amazon\b|The\b|Google\b)[^\n]{0,220})$",
    re.M | re.I,
)


def require(condition, message):
    if not condition:
        raise ValueError(message)


def run(*args):
    return subprocess.check_output(args, cwd=PROJECT, text=True).strip()


def tree(edges):
    output = run(
        "cargo", "tree", "--locked", "--offline", "--target", TARGET,
        "--prefix", "none", "--edges", edges, "--format", "{p}",
    )
    # Skip the local root. Cargo marks repeated dependencies and proc macros
    # with annotations after the version.
    return {tuple(row.split()[:2]) for row in output.splitlines()[1:]}


def packages():
    metadata = json.loads(run(
        "cargo", "metadata", "--offline", "--locked", "--format-version", "1",
        "--filter-platform", TARGET,
    ))
    checksums = {
        (p["name"], p["version"]): p["checksum"]
        for p in tomllib.loads((PROJECT / "Cargo.lock").read_text())["package"]
        if p.get("source") == REGISTRY
    }
    runtime = tree("normal,no-proc-macro")
    build = tree("normal,build")
    seen = set()
    for p in sorted(metadata["packages"], key=lambda x: (x["name"], x["version"])):
        if p["id"] == metadata["resolve"]["root"]:
            continue
        name, version = p["name"], p["version"]
        key = (name, "v" + version)
        require(p["source"] == REGISTRY and p["license"], f"Review source/license for {key}")
        seen.add(key)
        role = "normal" if key in runtime else "build" if key in build else "resolved"
        directory = Path(p["manifest_path"]).parent
        archive = directory.parents[2] / "cache" / directory.parent.name / f"{name}-{version}.crate"
        data = archive.read_bytes()
        digest = hashlib.sha256(data).hexdigest()
        require(digest == checksums[name, version], f"Archive differs from Cargo.lock: {key}")
        yield p, role, digest, data
    require(runtime <= build <= seen and runtime, "Unexpected Cargo dependency graph")


def legal_texts(p, data):
    """Read published files, including nested third-party notices, without extracting them."""
    texts = {}
    credits = set()
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as package:
        for member in package:
            if not member.isfile():
                continue
            path = PurePosixPath(member.name.split("/", 1)[1])
            if LEGAL.match(path.name) or str(path) == p["license_file"]:
                texts[str(path)] = package.extractfile(member).read().decode().rstrip("\r\n")
            elif p["name"] == "qrcodegen-no-heap" and str(path) == "src/lib.rs":
                header = package.extractfile(member).read(4096).decode().partition("*/")[0]
                require("Permission is hereby granted" in header, "Review QR generator notice")
                texts["src/lib.rs header"] = header + "*/"
            elif path.suffix.lower() in {".rs", ".c", ".h", ".s", ".pl"}:
                prefix = package.extractfile(member).read(4096).decode(errors="replace")
                credits.update(line.strip() for line in COPYRIGHT.findall(prefix))
    return texts, sorted(credits)


def write_sources(destination, crates, notices, library):
    """Keep the registry inputs byte-identical, with no local paths or package cache settings."""
    destination.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(dir=destination.parent) as tmp:
        staged = Path(tmp) / "sources.zip"
        with ZipFile(staged, "w") as archive:
            sums = []
            for name, digest, data in crates:
                archive.writestr(ZipInfo("crates/" + name), data)
                sums.append(f"{digest}  crates/{name}\n")
            archive.writestr(ZipInfo("SHA256SUMS"), "".join(sums))
            archive.writestr(ZipInfo("RUST-NOTICES.txt"), notices)
            if library:
                archive.writestr(ZipInfo("COPYRIGHT-library.html"), library)
            archive.writestr(ZipInfo("README.txt"), (
                f"MatterScout registry sources for {TARGET}\n\n"
                "Each .crate is the gzip-compressed tarball published to crates.io.\n"
                "Run sha256sum -c SHA256SUMS here and compare with the release Cargo.lock.\n"
                "Use tar -xzf crates/NAME-VERSION.crate to read an individual package.\n"
                "The MatterScout sources and build instructions accompany this archive separately.\n"
            ))
        staged.replace(destination)


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("output", type=Path, help="destination for RUST-NOTICES.txt")
    cli.add_argument("--sources", type=Path, help="also save the checksummed .crate sources in a ZIP")
    cli.add_argument("--rust-library", action="store_true", help="copy rustc's library notices alongside")
    args = cli.parse_args()
    html = args.output.with_name("COPYRIGHT-library.html")
    paths = [args.output, args.sources, html if args.rust_library else None]
    outputs = [p.resolve() for p in paths if p]
    require(len(outputs) == len(set(outputs)), "Choose distinct output paths")
    library = None
    if args.rust_library:
        sysroot = Path(run("rustc", "--print", "sysroot"))
        library = (sysroot / "share/doc/rust/COPYRIGHT-library.html").read_bytes()
    texts = {}
    counts = Counter()
    lines = []
    sources = []
    apache = (PROJECT / "src/native/LICENSE-rs-matter").read_text().rstrip("\r\n")
    registry = list(packages())
    # This crate ships the unadorned MIT terms without a project header.
    # Look them up before processing packages in alphabetical order.
    mit = next(legal_texts(p, data)[0]["LICENSE-MIT"]
               for p, _, _, data in registry if p["name"] == "linux-raw-sys")
    require(mit.startswith("Permission is hereby granted"), "Review MIT template")
    for p, role, digest, data in registry:
        name, version = p["name"], p["version"]
        ident = f"{name}-{version}"
        files, credits = legal_texts(p, data)
        if ident in {"cookie-factory-0.3.3", "void-1.0.2"}:
            # These archives name their authors and declare MIT without a standalone text.
            require(p["authors"] and p["license"] == "MIT", f"Review {ident} license")
            files["MIT terms"] = mit
            for author in p["authors"]:
                credits.append("Author listed in Cargo.toml: " + author.split("<")[0].strip())
        has_license = any(
            k.lower().startswith(("licen", "copying", "unlicense"))
            or k in {"MIT terms", "src/lib.rs header", p["license_file"]}
            for k in files
        )
        if not has_license:
            # Some published packages omit their workspace's license file.
            require(p["license"] in {
                "Apache-2.0", "MIT OR Apache-2.0", "Apache-2.0 OR MIT",
                "MIT/Apache-2.0", "Apache-2.0/MIT", "BlueOak-1.0.0 OR MIT OR Apache-2.0",
            }, f"Review missing license for {ident}")
            files["Apache-2.0 terms"] = apache
        counts[role] += 1
        lines.extend([f"\n{name} {version} [{role}]  {p['license']}", f"  SHA-256 {digest}"])
        for path, text in sorted(files.items()):
            require(text, f"Empty notice in {ident}/{path}")
            number = texts.setdefault(text, len(texts) + 1)
            lines.append(f"  [{number}] {path}")
        lines.extend("  " + credit for credit in credits)
        if args.sources:
            sources.append((ident + ".crate", digest, data))
    summary = ", ".join(f"{counts[k]} {k}" for k in ("normal", "build", "resolved"))
    header = [
        "MatterScout Rust dependency notices", TARGET, run("rustc", "--version"), summary, "",
        "Normal dependencies follow Cargo's regular edges without procedural macros.",
        "Build includes additional build dependencies and procedural macros.",
        "Resolved covers remaining packages in the target-filtered metadata.",
        "These categories describe the dependency graph before linker optimizations.",
        "Each SHA-256 identifies the original crates.io archive recorded in Cargo.lock.",
        "Numbers refer to shared license and notice texts below. Source header credits",
        "supplement the files shipped in each package. See also the exact crate sources.",
    ]
    if args.rust_library:
        header.append("See COPYRIGHT-library.html for this toolchain's Rust standard library.")
    notices = "\n".join(header + lines + ["\nLicense and notice texts\n"])
    notices += "".join(f"\n[{n}]\n{text}\n" for text, n in texts.items())
    args.output.parent.mkdir(parents=True, exist_ok=True)
    if args.sources:
        write_sources(args.sources, sources, notices, library)
    if args.rust_library:
        html.write_bytes(library)
    args.output.write_text(notices, encoding="utf-8")
    print(f"{sum(counts.values())} crates ({summary}), {len(texts)} distinct notices")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, KeyError, subprocess.CalledProcessError) as error:
        sys.exit(f"Could not generate Rust notices: {error}")
