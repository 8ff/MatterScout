#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Check local guide links and parse the examples without executing them."""

import json
from pathlib import Path
import re
import subprocess
import textwrap
from urllib.parse import unquote, urlsplit

ROOT = Path(__file__).resolve().parents[1]
FENCE = re.compile(r"^ *```(\w*) *\n(.*?)^ *``` *$", re.M | re.S)
REFERENCE = re.compile(r"""\]\(([^\s)]+)\)|(?:href|src)="([^"]+)""")


def anchors(text):
    result = set()
    for heading in re.findall(r"^#{1,6} +(.+)$", text, re.M):
        heading = re.sub(r"\[([^]]+)\]\([^)]+\)", r"\1", heading)
        slug = re.sub(r"[^\w -]", "", heading.lower()).replace(" ", "-")
        result.add(slug)
    return result


def main():
    names = subprocess.check_output(["git", "ls-files", "-z"], cwd=ROOT).decode().split("\0")
    files = {ROOT / name for name in names if name}
    guides = {f: f.read_text(encoding="utf-8") for f in files if f.suffix == ".md"}
    bodies = {f: FENCE.sub("", text) for f, text in guides.items()}
    slugs = {f: anchors(text) for f, text in bodies.items()}
    links = examples = 0
    for file, text in guides.items():
        name = file.relative_to(ROOT)
        for match in FENCE.finditer(text):
            lang, block = match.groups()
            body = textwrap.dedent(block)
            if lang == "json":
                json.loads(body)
            elif lang in ("sh", "bash"):
                result = subprocess.run([lang, "-n"], input=body, text=True, capture_output=True)
                if result.returncode:
                    raise SystemExit(f"Invalid {lang} example in {name}")
            else:
                continue
            examples += 1
        for md, html in REFERENCE.findall(bodies[file]):
            url = urlsplit(md or html)
            if url.scheme or url.netloc:
                continue
            target = (file.parent / unquote(url.path)).resolve() if url.path else file
            if target not in files and not any(target in f.parents for f in files):
                raise SystemExit(f"Missing local target in {name}: {md or html}")
            if url.fragment and target in slugs and unquote(url.fragment) not in slugs[target]:
                raise SystemExit(f"Missing section in {name}: {md or html}")
            links += 1
    if not links or not examples:
        raise SystemExit("Expected local links and command examples in the project guides.")
    print(f"Checked {links} local links and {examples} examples across {len(guides)} Markdown files.")


if __name__ == "__main__":
    main()
