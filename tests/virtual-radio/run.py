#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Test a local MatterScout image with isolated Thread radios and disposable state."""

import argparse
import contextlib
import hashlib
import io
import json
import os
import re
import secrets
import runpy
import signal
import socket
import stat
import subprocess
import tempfile
import time
from http.client import parse_headers
from pathlib import Path
from urllib.parse import urlencode

SOURCE = Path(__file__).resolve().parent
OUTPUT = SOURCE.parents[1] / "target" / "virtual-radio"
CLI = "/usr/local/bin/matterscout"


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def podman(*args, data=b""):
    # Keep credentials on stdin. Never print container logs or response bodies.
    return subprocess.run(
        ["podman", "--remote=false", *args], input=data, capture_output=True,
        timeout=90, check=True,
    ).stdout


@contextlib.contextmanager
def boot(image, command, state, control=None, radio=1):
    # Only this fixture gets the virtual UART. No USB, D-Bus or port publishing.
    flags = [
        "--pull=never", "--network=none", "--http-proxy=false", "--workdir=/work",
        "--security-opt=no-new-privileges", "--cap-add=NET_ADMIN,NET_RAW",
        "--device=/dev/net/tun", "--sysctl=net.ipv6.conf.all.forwarding=1",
        "--label=io.matterscout.qa=virtual-radio", "--entrypoint=/qa/simulate",
        "--env", f"QA_RADIO={radio}", "--log-driver=none",
        "--volume", f"{OUTPUT / 'bin'}:/qa:ro", "--volume", f"{state}:/work/state",
        "--volume", f"{state / 'otbr'}:/data",
    ]
    if control is not None:
        flags.extend(["--volume", f"{control}:/host/control:ro"])
    cid = podman("create", *flags, image, *command).decode().strip()
    require(re.fullmatch("[a-f0-9]{64}", cid), "Podman did not return a container ID")
    try:
        config = json.loads(podman("container", "inspect", cid))[0]["HostConfig"]
        require(config["NetworkMode"] == "none" and not config["PortBindings"],
                "Expected a private network without published ports")
        podman("start", cid)
        yield cid
    finally:
        podman("rm", "--force", "--time=10", cid)


def inside(cid, *args, data=b""):
    return podman("exec", "-i", cid, "timeout", "8", *args, data=data)


def wait_for(cid, what, probe, seconds=90):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            result = probe()
            if result:
                return result
        except subprocess.CalledProcessError as error:
            # A refused connection during startup is normal. Check Podman only
            # if the exec failed to launch or exited with the container.
            if error.returncode != 1:
                running = podman("container", "inspect", "--format", "{{.State.Running}}", cid)
                require(running.strip() == b"true", f"Container exited while waiting for {what}")
        time.sleep(2)
    raise RuntimeError(f"Timed out waiting for {what}")


def dashboard(cid, *, form=None, cookie=None, path="/", port=5580):
    # Connect from inside the private network with the production Host header.
    host = "10.0.2.100" + ("" if port == 80 else f":{port}")
    target = 5580 if port == 5580 else 5581
    headers = ["Host: " + host, "Connection: close"]
    body = b""
    if form:
        body = urlencode(form).encode()
        headers.extend(["Origin: http://" + host,
                        "Content-Type: application/x-www-form-urlencoded",
                        f"Content-Length: {len(body)}"])
    if cookie:
        headers.append(f"Cookie: {cookie}")
    route = ("POST " if form else "GET ") + path
    message = "\r\n".join([f"{route} HTTP/1.1", *headers, "", ""]).encode() + body
    raw = podman("exec", "-i", cid, "bash", "-ec", f"exec 3<>/dev/tcp/10.0.2.100/{target}; cat >&3; cat <&3",
                 data=message)
    result = io.BytesIO(raw)
    status = result.readline().split()
    require(len(status) >= 2, "Missing dashboard HTTP response")
    return int(status[1]), parse_headers(result), result.read()


def sign_in(cid, port=5580):
    status, headers, page = wait_for(cid, "dashboard", lambda: dashboard(cid, port=port), 130)
    csrf = re.search(rb'name="csrf" value="([0-9a-f]{32})"', page)
    require(status == 200 and headers.get("Cache-Control") == "no-store" and csrf
            and b'id="login-code"' in page, "Expected the sign-in form")
    prompt = inside(cid, CLI, "auth", "login")
    code = re.search(rb"(?m)^    ([A-Z2-9]{4}-[A-Z2-9]{4}-[A-Z2-9]{4})$", prompt)
    require(code, "Missing single-use sign-in code")
    fields = {"csrf": csrf[1], "code": code[1], "next": "/"}
    status, headers, _ = dashboard(cid, form=fields, path="/login", port=port)
    cookie = headers.get("Set-Cookie", "")
    require(status == 303 and headers.get("Location") == "/" and "HttpOnly" in cookie
            and "SameSite=Strict" in cookie, "Dashboard sign-in failed")
    return cookie.split(";", 1)[0]


def ot(cid, *command):
    lines = inside(cid, "ot-ctl", *command).splitlines()
    require(lines and lines[-1] == b"Done", "OTBR query failed")
    return b"\n".join(lines[:-1])


def join_peer(cid):
    # A fresh name rules out an old SRP lease after a restart.
    suffix = secrets.token_hex(8)
    podman("exec", "--detach", cid, "/qa/simulate", "peer", suffix)
    name = f"{suffix}-0000000000000002._matter._tcp.".encode()
    wait_for(cid, "new SRP registration",
             lambda: name in ot(cid, "srp", "server", "service").lower())
    require(re.search(rb"node\s+2\s+registered", inside(cid, CLI, "registrations")),
            "MatterScout did not discover the simulated service")
    require(re.search(rb"[a-fA-F0-9]{16}", ot(cid, "neighbor", "table")),
            "Simulated child missing from the neighbor table")
    ot(cid, "meshdiag", "topology", "ip6-addrs", "children")


def automatic_updates(cid, cookie, enable):
    path = "/gateway/automatic"
    status, _, page = dashboard(cid, cookie=cookie, path="/settings")
    form = re.search(rb'<form [^>]*action="/gateway/automatic">(.*?)</form>', page, re.S)
    require(status == 200 and form and b"<script" not in page, "Missing managed update control")
    fields = dict(re.findall(rb'name="([a-z]+)"[^>]*value="([^"]+)"', form[1]))
    label = b"Enable automatic updates" if enable else b"Disable automatic updates"
    require(label in form[1] and fields[b"automatic"] == (b"on" if enable else b"off"),
            "Incorrect automatic update preference")
    require(dashboard(cid, path=path, form=fields)[0] == 401, "Sign-in must be required")
    status, headers, _ = dashboard(cid, cookie=cookie, path=path, form=fields)
    require(status == 303 and headers.get("Location") == "/settings#gateway",
            "Failed to save automatic update preference")
    require(dashboard(cid, cookie=cookie, path=path, form=fields)[0] == 422,
            "An old update form should be rejected")
    status, _, page = dashboard(cid, cookie=cookie, path="/settings")
    require(status == 200 and label not in page, "Update switch did not change")


def dashboard_access(cid, cookie):
    for route in ("/agent", "/agent/claim", "/mcp"):
        require(dashboard(cid, path=route)[0] == 403, "Agent endpoint visible to a LAN peer")
    path = "/gateway/listen"
    for mode in (b"local", b"all"):
        status, _, page = dashboard(cid, cookie=cookie, path="/settings")
        form = re.search(rb'<form [^>]*action="/gateway/listen">(.*?)</form>', page, re.S)
        require(status == 200 and form, "Missing dashboard access control")
        fields = dict(re.findall(rb'name="([a-z]+)"[^>]*value="([^"]+)"', form[1]))
        current = re.search(rb'name="listen" value="(local|all)" checked>', form[1])
        require(current and current[1] != mode and fields[b"port"] == b"5580",
                "Unexpected dashboard access setting")
        fields[b"listen"] = mode
        require(dashboard(cid, path=path, form=fields)[0] == 401, "Sign-in must be required")
        status, _, result = dashboard(cid, cookie=cookie, path=path, form=fields)
        require(status == 200 and b"Restart required" in result, "Expected manual restart with inert control")
        require(dashboard(cid, cookie=cookie, path=path, form=fields)[0] == 422, "Stale access change")


def save_backup(cid, cookie):
    status, _, page = dashboard(cid, cookie=cookie, path="/settings")
    token = re.search(rb'name="csrf" value="([0-9a-f]{32})"', page)
    require(status == 200 and token, "Missing signed-in settings")
    password = secrets.token_hex(24).encode()
    form = dict(csrf=token[1], password=password, repeat=password)
    status, meta, archive = dashboard(cid, cookie=cookie, path="/backup/export", form=form)
    require(status == 200 and meta.get("Cache-Control") == "no-store"
            and meta.get("Content-Type") == "application/octet-stream"
            and int(meta["Content-Length"]) == len(archive)
            and archive.startswith(b"-----BEGIN AGE ENCRYPTED FILE-----"),
            "The dashboard did not deliver a complete encrypted backup")
    return archive, password


def exercise(cid, state, cookie=None, port=5580):
    if cookie:
        status, _, page = wait_for(cid, "restored dashboard", lambda: dashboard(cid, cookie=cookie), 130)
        require(status == 200 and b'id="login-code"' not in page and b'Devices' in page,
                "The original session was not restored")
    else:
        cookie = sign_in(cid, port)
    require(not os.path.lexists(state / ".starting"), "First-start marker was not cleared")
    require(not os.path.lexists(state / ".restore-radio"), "Restore was not confirmed")
    status = inside(cid, "bash", "-ec", f"exec {CLI} status 2>&1")
    require(b"leader" in status and b"offline" not in status.lower(),
            "Expected a live controller and Thread leader")
    print("  Signed in and confirmed Thread attachment.", flush=True)
    join_peer(cid)
    print("  Verified the simulated child and its SRP registration.", flush=True)

    def online():
        code, _, page = dashboard(cid, cookie=cookie, port=port)
        return code == 200 and b'class="device health online"' in page

    wait_for(cid, "a successful dashboard radio health check", online)
    print("  Dashboard reports a healthy radio.", flush=True)
    native = state / "native"
    require(stat.S_ISDIR(native.lstat().st_mode) and (native / "controller.sock").is_socket(),
            "Missing controller socket")
    identity = native / "identity.bin"
    info = identity.lstat()
    require(stat.S_ISREG(info.st_mode) and stat.S_IMODE(info.st_mode) == 0o600
            and info.st_uid == os.getuid() and info.st_size > 0,
            "Expected a private owner-only controller identity")
    dataset = ot(cid, "dataset", "active", "-x")
    require(re.fullmatch(rb"[a-fA-F0-9]{2,508}", dataset), "Missing active Thread dataset")
    return (hashlib.sha256(dataset).digest(), hashlib.sha256(identity.read_bytes()).digest(),
            ot(cid, "extaddr")), cookie


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image", help="Trusted local tag or ID, e.g. localhost/matterscout:test")
    args = parser.parse_args()
    require(os.getuid() != 0 and os.geteuid() != 0, "Run as a regular Linux user")
    require(not args.image.startswith("-"), "Expected a local image name")
    os.umask(0o077)
    OUTPUT.mkdir(parents=True, exist_ok=True)
    os.environ["TMPDIR"] = str(OUTPUT)
    for key in ("CONTAINER_HOST", "CONTAINER_CONNECTION"):
        os.environ.pop(key, None)
    try:
        image = json.loads(podman("image", "inspect", args.image))[0]
    except subprocess.CalledProcessError:
        message = "Cannot inspect the local image. Check the tag and rootless Podman."
        raise RuntimeError(message) from None
    config = image["Config"]
    command = (config.get("Entrypoint") or []) + (config.get("Cmd") or [])
    require(command == ["/usr/local/bin/matterscout-entrypoint", "start"],
            "Expected the packaged MatterScout image")
    # Match the installed launcher, which explicitly requests the real gateway.
    command[-1] = "container-start"
    log = OUTPUT / "build.log"
    print("Preparing virtual radios. See target/virtual-radio/build.log", flush=True)
    with log.open("wb") as output:
        build = subprocess.run(["bash", SOURCE / "build.sh"], stdout=output, stderr=output)
    require(build.returncode == 0, f"Could not build virtual radios. See {log}")

    with tempfile.TemporaryDirectory(dir=OUTPUT) as root, tempfile.TemporaryDirectory(dir="/tmp") as ipc:
        # An inert private socket enables managed Settings without connecting
        # a test controller to the host service manager or the internet.
        control = Path(ipc) / "control"
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as fixture:
            fixture.bind(str(control))
        state = Path(root) / "state"
        (state / "otbr").mkdir(mode=0o700, parents=True)
        (state / ".starting").mkdir(mode=0o700)
        print("First boot with the installer's marker", flush=True)
        with boot(image["Id"], command, state, control) as cid:
            before, cookie = exercise(cid, state)
            original = ot(cid, "eui64")
            dashboard_access(cid, cookie)
            automatic_updates(cid, cookie, True)
            archive, password = save_backup(cid, cookie)

        print("Reviewing and importing the encrypted download on a clean gateway", flush=True)
        replacement = Path(root) / "replacement"
        replacement.mkdir(mode=0o700)
        browser_import = runpy.run_path(str(SOURCE.parent / "migration.py"))["browser_import"]
        browser_import(image["Id"], replacement, archive, password)
        restored = replacement / "state"
        require((state / "access.json").read_bytes() == (restored / "access.json").read_bytes(),
                "Access records changed during the move")
        print("Verifying the original session and network on a different Thread radio", flush=True)
        require((state / "updates.json").read_bytes() == (restored / "updates.json").read_bytes(),
                "Automatic update settings changed during the move")
        require((restored / "dashboard-listen").read_bytes() == b"all 5580\n",
                "Dashboard access changed during the move")
        require((restored / ".restore-radio").is_file(), "Missing import receipt")
        with boot(image["Id"], command, restored, control, radio=3) as cid:
            after, _ = exercise(cid, restored, cookie)
            require(ot(cid, "eui64") != original, "Expected a replacement hardware ID")
            automatic_updates(cid, cookie, False)
            inside(cid, CLI, "listen", "all", "80")
        require(before == after, "The migration changed the Thread dataset or identity")

        print("Restarting with the restored state", flush=True)
        with boot(image["Id"], command, restored, radio=3) as cid:
            after, _ = exercise(cid, restored, port=80)
            require(dashboard(cid)[0] == 403, "Remote peer reached the local fallback")
            require(dashboard(cid, port=80, path="/mcp")[0] == 403, "Custom port reached MCP")
        require(before == after, "Thread dataset or controller identity changed on restart")

        print("Checking refusal to replace a missing installation", flush=True)
        empty = Path(root) / "unmarked"
        (empty / "otbr").mkdir(mode=0o700, parents=True)
        with boot(image["Id"], command, empty) as cid:
            require(podman("wait", cid).strip() == b"78", "Expected a configuration error")
        require(list(empty.iterdir()) == [empty / "otbr"] and not any((empty / "otbr").iterdir()),
                "Unexpected data created in an unmarked directory")
    print("Passed. Thread dataset and controller identity preserved. Temporary state removed.")


if __name__ == "__main__":
    def interrupted(number, frame):
        raise SystemExit(128 + number)

    signal.signal(signal.SIGTERM, interrupted)
    signal.signal(signal.SIGHUP, interrupted)
    try:
        main()
    except subprocess.CalledProcessError as error:
        message = f"Podman {error.cmd[2]} failed with exit code {error.returncode}."
        raise SystemExit(message) from None
    except subprocess.TimeoutExpired as error:
        raise SystemExit(f"Podman {error.cmd[2]} timed out.") from None
    except (OSError, RuntimeError) as error:
        raise SystemExit(f"Virtual radio test failed. {error}") from None
