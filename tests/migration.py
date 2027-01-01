#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Test encrypted gateway moves through the CLI and setup forms using offline fixtures."""

import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import re
import secrets
import select
import stat
import struct
import subprocess
import tempfile
import time
from http.client import parse_headers
from urllib.parse import urlencode


def sample_thread():
    # Only the shape of a saved Active Operational Dataset. No live keys or radio IDs.
    fields = [(0, 3), (1, 2), (2, 8), (3, 7), (5, 16), (7, 8), (14, 8)]
    data = b"".join(bytes((tag, length)) + bytes([tag]) * length for tag, length in fields)
    return struct.pack("<HH", 1, len(data)) + data


def populate(state):
    def save(name, contents):
        (state / name).write_text(json.dumps(contents, separators=(",", ":")), encoding="utf-8")

    thread = state / "otbr/thread"
    thread.mkdir(exist_ok=True)
    (thread / "0_abc.data").write_bytes(sample_thread())
    for node, name, paths in [(10, "Sample plug", ["1/6/0"]), (11, "Sample motion", ["1/1030/0", "2/1030/0"])]:
        save(f"native/node-{node}.json",
             dict(id=node, vendor=4476, product=12, name=name, paths=paths, device_index=node))
    for node in (12, 13):
        pending = dict(id=node, vendor=4476, product=14, name="", paths=[], pending_index=node)
        save(f"native/node-{node}.json", pending if node == 12 else dict(awaiting_interview=pending))
    save("native/labels.json", {"10": dict(name="Reading light", room="Study"),
                               "11": dict(name="Presence", room="Study")})

    records = []
    delay = 7200
    for endpoint in [1, 2]:
        rule = dict(name=f"Study motion {endpoint}", when=dict(motion=f"11-{endpoint}"),
                    then=dict(state="follow_motion", power="10-1", off_delay_secs=delay))
        ident = 2**63 + endpoint * 2 - 1
        records.append(dict(id=f"{ident:016x}", version=f"{ident + 1:016x}", enabled=endpoint == 1,
                            origin="dashboard", rule=rule, countdown_revision=endpoint * 2))
    save("rules.json", dict(schema=1, generation=4, records=records))
    group = dict(target=dict(node=10, endpoint=1), links=[[dict(node=11, endpoint=1), delay]], revisions=[2])
    started = dict(secs_since_epoch=int(time.time()) - 10, nanos_since_epoch=0)
    save("native/countdowns.json", [dict(started=started, group=group)])

    handler = state / "scripts/example"
    (handler.parent / "templates").mkdir(parents=True)
    handler.write_text("#!/bin/sh\nexit 1\n")
    handler.chmod(0o700)
    (handler.parent / "templates/message.txt").write_text("Example message")
    save("settings.json", dict(
        script=dict(revision=1, value="/work/state/scripts/example", filters=["button"], paused=False),
        slack=dict(revision=2, value="https://hooks.slack.com/services/sample/unused/placeholder",
                   filters=["motion", "clear"], paused=True)))


def inventory(state):
    """Compare durable files and the timestamps used for pending device reservations."""
    result = {}
    for path in state.rglob("*"):
        name = str(path.relative_to(state))
        assert not path.is_symlink()
        if name == ".restore-radio":
            assert path.is_file() and path.stat().st_size == 32
            assert stat.S_IMODE(path.stat().st_mode) == 0o600
            continue
        if path.is_dir() or name in ("actions.lock", "native/.labels.lock", "native/controller.sock"):
            continue
        assert path.is_file()
        meta = path.stat()
        modified = meta.st_mtime_ns if name.startswith("native/node-") else None
        result[name] = (hashlib.sha256(path.read_bytes()).digest(), stat.S_IMODE(meta.st_mode), modified)
    return result


def browser_import(image, dest, archive, password):
    """Exercise the installer HTTP forms inside a private network namespace."""
    podman = ["podman", "--remote=false"]
    process = subprocess.run(
        [*podman, "run", "--detach", "--pull=never", "--network=none", "--cap-drop=all",
         "--http-proxy=false", "--security-opt=no-new-privileges", "--log-driver=none",
         "--read-only", "--volume", f"{dest}:/work", "--entrypoint=/bin/sleep", image, "300"],
        capture_output=True, timeout=30, check=True)
    cid = process.stdout.decode().strip()
    assert re.fullmatch("[a-f0-9]{64}", cid)
    session = ""

    def http(route="/", fields=None, content_type="application/x-www-form-urlencoded"):
        method = "GET" if fields is None else "POST"
        headers = [f"{method} {route} HTTP/1.1", "Host: 127.0.0.1:5580", "Connection: close"]
        body = b""
        if session:
            headers.append("Cookie: " + session)
        if fields is not None:
            body = fields if isinstance(fields, bytes) else urlencode(fields).encode()
            headers += ["Origin: http://127.0.0.1:5580", "Content-Type: " + content_type,
                        f"Content-Length: {len(body)}"]
        request = "\r\n".join([*headers, "", ""]).encode() + body
        # Keep setup codes, access credentials and backup contents out of argv and logs.
        reply = subprocess.run(
            [*podman, "exec", "-i", cid, "bash", "-ec", "exec 3<>/dev/tcp/127.0.0.1/5580; cat >&3; cat <&3"],
            input=request, capture_output=True, timeout=90, check=True)
        buffer = io.BytesIO(reply.stdout)
        status = int(buffer.readline().split()[1])
        meta = parse_headers(buffer)
        contents = buffer.read()
        assert meta["Cache-Control"] == "no-store" and int(meta["Content-Length"]) == len(contents)
        return status, meta, contents

    def field(name, page):
        match = re.search(rb'name="' + name + rb'"[^>]* value="([0-9a-f]{32})"', page)
        assert match
        return match[1]

    def upload(token):
        boundary = secrets.token_hex(20)
        body = bytearray()
        for name, data in [("csrf", token), ("backup", archive), ("password", password.rstrip(b"\n"))]:
            filename = '; filename="gateway.tar.age"' if name == "backup" else ""
            body.extend(f'--{boundary}\r\nContent-Disposition: form-data; name="{name}"{filename}\r\n\r\n'.encode())
            body.extend(data + b"\r\n")
        body.extend(f"--{boundary}--\r\n".encode())
        code, _, _ = http("/setup/review", bytes(body), "multipart/form-data; boundary=" + boundary)
        assert code == 303 and not (dest / "state").exists()
        code, _, page = http()
        assert code == 200 and b"Backup verified" in page and b"replacement with Thread firmware" in page
        return field(b"revision", page)

    try:
        with subprocess.Popen([*podman, "exec", cid, "/usr/local/bin/matterscout", "import", "--first-start"],
                              stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                              stderr=subprocess.PIPE, bufsize=0) as setup:
            try:
                output = b""
                end = time.monotonic() + 30
                while True:
                    ready, _, _ = select.select([setup.stderr], [], [], max(0, end - time.monotonic()))
                    assert ready, "Timed out waiting for browser setup"
                    data = os.read(setup.stderr.fileno(), 4096)
                    assert data and len(output) < 65536, "Setup did not start"
                    output += data
                    code = re.search(rb"One-time setup code: ([A-Z2-9-]{14})", output)
                    if code:
                        break
                status, _, page = http()
                assert status == 200 and b'name="backup"' not in page
                status, headers, _ = http("/setup/login", {"csrf": field(b"csrf", page), "code": code[1]})
                assert status == 303
                session = headers["Set-Cookie"].split(";")[0]
                status, _, page = http()
                assert status == 200 and b"/setup/new" in page and b"/setup/review" in page
                token = field(b"csrf", page)
                old = upload(token)
                assert http("/setup/cancel", {"csrf": token})[0] == 303
                assert not list(dest.glob(".matterscout-restore-*")) and not (dest / "state").exists()
                new = upload(token)
                assert old != new
                assert http("/setup/restore", dict(csrf=token, revision=old, confirm="restore"))[0] == 403
                assert not (dest / "state").exists()
                status, _, _ = http("/setup/restore", dict(csrf=token, revision=new, confirm="restore"))
                assert status == 200 and setup.wait(timeout=20) == 0
                assert list(dest.iterdir()) == [dest / "state"]
            finally:
                if setup.poll() is None:
                    setup.terminate()
    finally:
        subprocess.run([*podman, "rm", "--force", "--time=1", cid], check=True, timeout=30, capture_output=True)


def exercise(image, root):
    def command(mounts, *args, password=None, success=True):
        cmd = ["podman", "--remote=false", "run", "--rm", "--interactive", "--pull=never",
               "--network=none", "--http-proxy=false", "--cap-drop=all", "--read-only",
               "--security-opt=no-new-privileges", "--log-driver=none"]
        for source, target in mounts:
            cmd.extend(["--volume", f"{source}:{target}"])
        cmd.extend([image, *args])
        if password:
            cmd.append("--passphrase-stdin")
        reply = subprocess.run(cmd, input=password or b"", timeout=120, capture_output=True)
        # Access commands print credentials. Never echo their output in CI.
        if (reply.returncode == 0) != success or reply.returncode not in (0, 1):
            raise AssertionError(f"Unexpected {args[0]} status {reply.returncode}")
        return reply.stdout

    state = root / "source/state"
    dest = root / "destination"
    files = root / "exchange"
    for directory in (state / "otbr", state / ".starting", dest, files):
        directory.mkdir(parents=True)
    source = [(state, "/work/state"), (state / "otbr", "/data")]
    command(source, "container-prepare")
    (state / ".starting").rmdir()
    populate(state)
    command(source, "auth", "connect", "Test client", "--raw")
    command(source, "auth", "invite", "Guest", "--raw")
    command(source, "auth", "login")

    original = inventory(state)
    assert {"access.json", "native/identity.bin", "settings.json", "native/countdowns.json"} <= original.keys()
    password = secrets.token_hex(24).encode() + b"\n"
    export = [(path, mount + ":ro") for path, mount in source] + [(files, "/transfer")]
    restore = [(dest, "/work"), (files, "/transfer:ro")]
    archive = files / "gateway.tar.age"
    name = "/transfer/" + archive.name
    command(export, "export", name, password=password)
    assert stat.S_IMODE(archive.stat().st_mode) == 0o600
    good = archive.read_bytes()
    assert good.startswith(b"-----BEGIN AGE ENCRYPTED FILE-----")
    command(export, "export", name, password=password, success=False)
    assert archive.read_bytes() == good and inventory(state) == original

    middle = len(good) // 2
    changed = good[:middle] + (b"A" if good[middle] != 65 else b"B") + good[middle + 1:]
    for data, secret in [(good, b"incorrect passphrase\n"), (good[:-200], password),
                         (changed, password), (good + b"trailing data", password)]:
        archive.write_bytes(data)
        command(restore, "import", name, password=secret, success=False)
        assert not list(dest.iterdir())

    archive.write_bytes(good)
    result = command(restore, "import", name, password=password)
    assert (dest / "state/.restore-radio").is_file()
    assert all(part in result for part in [b"2 paired", b"2 pending", b"2 labeled", b"2 rules",
                                           b"1 paused", b"1 timer", b"2 notification"])
    assert inventory(dest / "state") == original
    command(restore, "import", name, password=password, success=False)
    assert inventory(dest / "state") == original and list(dest.iterdir()) == [dest / "state"]
    check = [(dest / "state", "/work/state:ro"), (dest / "state/otbr", "/data:ro")]
    command(check, "check-state")
    wizard = root / "wizard"
    wizard.mkdir()
    browser_import(image, wizard, good, password)
    assert (wizard / "state/.restore-radio").read_bytes() == (dest / "state/.restore-radio").read_bytes()
    assert inventory(wizard / "state") == original
    print(f"Encrypted CLI and browser migrations verified across {len(original)} files.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image", help="full ID of a locally built MatterScout image")
    args = parser.parse_args()
    if os.geteuid() == 0 or not re.fullmatch(r"(?:sha256:)?[a-f0-9]{64}", args.image):
        parser.error("Run as a regular user with a full local image ID.")
    os.umask(0o077)
    with tempfile.TemporaryDirectory() as directory:
        exercise(args.image, Path(directory))


if __name__ == "__main__":
    main()
