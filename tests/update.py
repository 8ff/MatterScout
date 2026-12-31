#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Run the installed CLI against a disposable HTTPS release, optionally with a real .run."""

import hashlib
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import runpy
import ssl
import subprocess
import sys
import tempfile
import threading
import tomllib
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[1]
API = "/repos/8ff/MatterScout/releases/latest"
CDN = "https://release-assets.githubusercontent.com"
CURRENT = "0.0.0"
PIN = "a" * 64
STUB = r"""#!/usr/bin/env bash
set -eu
case ${0##*/} in
    podman)
        [[ $1 == --remote=false ]]
        shift
        case "$1 $2" in
            "image inspect")
                [[ $4 == *org.opencontainers.image.version* ]]
                if [[ $5 == "$OLD_IMAGE" ]]; then echo "$CURRENT"; else echo "$TARGET"; fi ;;
            "image exists"|"tag $NEW_IMAGE") [[ ${!#} == *"$NEW_IMAGE" ]] ;;
            "container exists") [[ $3 == matterscout ]]; exit 1 ;;
            "info --format") echo 'true crun' ;;
            "build --pull=missing")
                [[ -x ${!#}/payload/usr/local/libexec/matter-gw ]]
                while [[ $1 != --iidfile ]]; do shift; done
                echo "$NEW_IMAGE" > "$2" ;;
            "run --rm")
                [[ $* == *"--network=none"* ]]
                if [[ ${!#} == --version ]]; then
                    [[ $* == *"--user=65534:65534"* && $* == *"--read-only"* ]]
                else
                    [[ ${!#} == check ]]
                fi ;;
            *) exit 99 ;;
        esac ;;
    systemctl)
        case "$2" in
            show-environment|daemon-reload) ;;
            show)
                if [[ $3 == --property=ActiveState ]]; then echo inactive
                else echo "$HOME/.config/systemd/user/matterscout.service"; fi ;;
            *) exit 99 ;;
        esac ;;
    *) exit 99 ;;
esac
"""


def digest(data):
    return hashlib.sha256(data).hexdigest()


class Release(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        requests.append(self.path)
        assert not self.headers.get("Authorization") and not self.headers.get("Cookie")
        assert self.headers["User-Agent"] == "MatterScout-updater"
        if self.path == API:
            assert self.headers["Accept"] == "application/vnd.github+json"
            body = metadata if isinstance(metadata, bytes) else json.dumps(metadata).encode()
            self.send_response(status)
        elif self.path.startswith(download):
            self.send_response(302)
            self.send_header("Location", redirect + "/assets/" + self.path[len(download):])
            body = b""
        else:
            assert self.path.startswith("/assets/")
            body = files[self.path[len("/assets/"):]]
            self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def publish():
    global metadata, status, files, redirect
    status, redirect = 200, CDN
    files = {name: package, "SHA256SUMS": sums}
    metadata = dict(tag_name="v" + target, draft=False, prerelease=False,
                    assets=[dict(name=n, size=len(body), state="uploaded",
                                 digest="sha256:" + digest(body),
                                 browser_download_url="https://github.com" + download + n)
                            for n, body in files.items()])


def run(*args, rc=0, current=CURRENT, **changes):
    requests.clear()
    result = subprocess.run([launcher, *args], cwd=root, capture_output=True, timeout=30,
                            env=dict(env, CURRENT=current, **changes), stdin=subprocess.DEVNULL)
    text = (result.stdout + result.stderr).decode()
    assert result.returncode == rc and "Traceback" not in text, (args, result.returncode, text)
    assert not list(tmp.iterdir()), "update left temporary files behind"
    if rc:
        assert not applied.exists() and pin.read_text().strip() == PIN
    return text


if os.geteuid() == 0:
    raise SystemExit("Run as a regular user.")
if len(sys.argv) > 2:
    raise SystemExit("Usage: python3 -I tests/update.py [release-directory]")

real = len(sys.argv) == 2
if real:
    target = tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]["version"]
else:
    target = "0.10.0"
host = os.uname()
platforms = {"x86_64": "amd64", "aarch64": "arm64"}
helper = runpy.run_path(ROOT / "deploy/update.py")
for machine in ("x86_64", "aarch64", "armv7l", "riscv64"):
    with patch("os.uname") as uname:
        uname.return_value.sysname = "Linux"
        uname.return_value.machine = machine
        if machine in platforms:
            assert helper["architecture"]() == platforms[machine]
        else:
            try:
                helper["architecture"]()
            except helper["UpdateError"]:
                pass
            else:
                raise AssertionError("Unexpected architecture accepted")
name = f"matterscout-{target}-linux-{platforms[host.machine]}.run"
download = f"/8ff/MatterScout/releases/download/v{target}/"
if real:
    directory = Path(sys.argv[1])
    package = (directory / name).read_bytes()
    sums = (directory / "SHA256SUMS").read_bytes()
else:
    package = b'#!/bin/bash\nset -eu\n[[ $* == "--update $OLD_IMAGE $TARGET" ]]\ntouch "$HOME/applied"\n'
    sums = f"{digest(package)}  {name}\n".encode()

with tempfile.TemporaryDirectory() as work, HTTPServer(("127.0.0.1", 0), Release) as server:
    root = Path(work)
    cert, key = root / "test.crt", root / "test.key"
    subprocess.run(["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256",
                    "-nodes", "-keyout", key, "-out", cert, "-days", "1", "-subj", "/CN=localhost",
                    "-addext", "subjectAltName=IP:127.0.0.1"], check=True, stderr=subprocess.PIPE)
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(cert, key)
    server.socket = tls.wrap_socket(server.socket, server_side=True)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    requests = []
    home, tmp, runtime, commands = (root / s for s in ("test home", "tmp", "runtime", "bin"))
    base = home / ".local/share/matterscout"
    launcher = home / ".local/bin/matterscout"
    unit = home / ".config/systemd/user/matterscout.service"
    state = base / "state"
    updater, pin, receipt = (base / s for s in ("update.py", "image-id", "installed.sha256"))
    applied = home / "applied"
    for folder in (tmp, runtime, commands, base, launcher.parent, unit.parent, state, state / "otbr"):
        folder.mkdir(mode=0o700, parents=True)
    (state / "fixture").write_bytes(b"preserve")
    # Change the transport in this copy only. Production has no endpoint overrides.
    source = (ROOT / "deploy/update.py").read_text()
    original = "http.client.HTTPSConnection(target.netloc,"
    assert source.count(original) == 1
    updater.write_text(source.replace(original, f'http.client.HTTPSConnection("127.0.0.1", {server.server_port},'))
    launcher.write_bytes((ROOT / "deploy/matterscout").read_bytes())
    launcher.chmod(0o700)
    unit.write_text("previous unit\n")
    pin.write_text(PIN + "\n")
    receipt.write_text("".join(f"{digest(p.read_bytes())}  {p}\n" for p in (launcher, unit, pin, updater)))
    for cmd in ("podman systemctl busctl crun newuidmap newgidmap slirp4netns xdg-dbus-proxy "
                "bluetoothctl setfacl").split():
        (commands / cmd).write_text(STUB)
        (commands / cmd).chmod(0o700)
    env = dict(HOME=str(home), OLD_IMAGE=PIN, NEW_IMAGE="b"*64, TARGET=target, TMPDIR=str(tmp),
               XDG_RUNTIME_DIR=str(runtime), SSL_CERT_FILE=str(cert), PATH=f"{commands}:/usr/bin:/bin")

    publish()
    other = "arm64" if host.machine == "x86_64" else "amd64"
    metadata["assets"][0]["name"] = f"matterscout-{target}-linux-{other}.run"
    assert "Expected exactly one" in run("update", "--check", rc=1) and requests == [API]
    publish()
    assert "update" in run("--help") and "--check" in run("update", "--help")
    run("update", "--force", rc=1)
    run("update", "--check", "extra", rc=1)
    assert "0.0.0" in run("--version") and not requests
    assert "available" in run("update", "--check")
    assert requests == [API] and not applied.exists()
    assert "up to date" in run("update", current=target) and requests == [API]
    assert "newer" in run("update", current="100.0.0") and requests == [API]
    if not real:
        assert "available" in run("update", "--check", current="0.9.9")
        saved = updater.read_bytes()
        updater.write_bytes(saved + b"# local change\n")
        assert "edited" in run("update", rc=1) and not requests
        updater.write_bytes(saved)
        assert "TLS" in run("update", rc=1, SSL_CERT_FILE=str(root / "missing")) and not requests
        for status in (404, 403, 429, 500):
            assert "MatterScout:" in run("update", rc=1) and requests == [API]
        status = 200
        for metadata in (b"invalid", None, [], {}, dict(prerelease=True)):
            run("update", rc=1)
        for change in (dict(tag_name="v1.2.3-rc1"), dict(tag_name="v01.2.3"), dict(tag_name="bad"),
                       dict(tag_name="v1.2.3/other"), dict(draft=True), dict(prerelease=True),
                       dict(assets=[]), dict(assets=[None])):
            publish()
            metadata.update(change)
            run("update", rc=1)
            assert requests == [API]
        for change in (dict(state="pending"), dict(digest=None), dict(size=-1), dict(size=1<<32),
                       dict(browser_download_url="https://example.invalid/installer")):
            publish()
            metadata["assets"][0].update(change)
            run("update", rc=1)
            assert requests == [API]
        publish()
        metadata["assets"].append(metadata["assets"][0])
        run("update", rc=1)
        for bad_redirect in ("http://release-assets.githubusercontent.com", "https://example.invalid",
                             "https://release-assets.githubusercontent.com.example.invalid"):
            publish()
            redirect = bad_redirect
            run("update", rc=1)
            assert len(requests) == 2
        for altered in (sums + sums, sums.replace(name.encode(), b"other.run"), b""):
            publish()
            files["SHA256SUMS"] = altered
            metadata["assets"][1].update(size=len(altered), digest="sha256:" + digest(altered))
            run("update", rc=1)
            assert not any(n.endswith(".run") for n in requests)
        for key, body in (("SHA256SUMS", b"bad"), (name, package[:-1]),
                          (name, package + b"x"), (name, b"x" + package[1:])):
            publish()
            files[key] = body
            run("update", rc=1)
        assert not applied.exists()

    publish()
    assert "Updated MatterScout" in run("update")
    assert requests == [API, download + "SHA256SUMS", "/assets/SHA256SUMS", download + name, "/assets/" + name]
    if real:
        assert updater.read_text() == source and pin.read_text().strip() == env["NEW_IMAGE"]
        assert target in run("--version")
    else:
        assert applied.is_file()
    assert (state / "fixture").read_bytes() == b"preserve" and not (state / ".starting").exists()
    server.shutdown()
print("Update passed with " + ("the packaged installer." if real else "a local HTTPS release and failure cases."))
