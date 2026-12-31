#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Start the release image with its defaults on an ephemeral loopback port."""

import argparse
import html as html_text
import http.client
from pathlib import Path
import re
import subprocess
import tempfile
import time
import urllib.parse


def exercise(port, status_pipe=None):
    # The public URL always uses 5580. Connect to our disposable port only,
    # even on a machine running its own gateway at the documented address.
    host = "127.0.0.1:5580"
    session = ""

    def request(path, status=200, form=None, origin=None, destination=None):
        connection = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
        try:
            headers = {"Host": host, "Cookie": session}
            body = None
            if form is not None:
                headers["Origin"] = origin or "http://" + host
                headers["Content-Type"] = "application/x-www-form-urlencoded"
                body = urllib.parse.urlencode(form)
            connection.request("GET" if body is None else "POST", path, body, headers)
            response = connection.getresponse()
            html = response.read().decode()
            assert response.status == status, (path, response.status, status)
            assert response.getheader("Cache-Control") == "no-store"
            assert "<script" not in html.lower() and 'id="login-code"' not in html
            if status == 303:
                location = destination or ("/?result=updated" if path == "/power" else "/")
                assert response.getheader("Location") == location
            return html, response.getheader("Set-Cookie")
        finally:
            connection.close()

    for _ in range(60):
        try:
            html, _ = request("/")
            break
        except (OSError, http.client.HTTPException):
            time.sleep(0.2)
    else:
        raise RuntimeError("The setup dashboard did not start.")
    assert "No USB stick detected" in html
    assert "Closet light" not in html and "SLZB-07" in html
    if status_pipe is not None:
        assert "Try sample devices" not in html and "retry automatically" in html
        request("/power", 403, {})
        for code, message in [(b"A", "USB stick unavailable"), (b"D", "More than one USB stick"),
                              (b"T", "Thread network interface unavailable"), (b"M", "No USB stick detected")]:
            status_pipe.write(code)
            status_pipe.flush()
            for _ in range(50):
                page, _ = request("/")
                if message in page:
                    break
                time.sleep(0.1)
            else:
                raise AssertionError("Waiting page did not change to " + message)
            assert "Try sample devices" not in page
        return
    assert "Try sample devices" in html
    _, cookie = request("/demo", 303)
    assert "HttpOnly" in cookie and "SameSite=Strict" in cookie
    session = cookie.split(";")[0]
    html, _ = request("/")
    assert "Demo mode" in html and "Wall switch" in html
    token = re.search(r'name="csrf" value="([a-f0-9]+)"', html)[1]

    def check_light(state):
        page, _ = request("/")
        assert f'name="state" value="{state}" aria-pressed="true"' in page

    check_light("on")
    power = dict(csrf=token, node=4, endpoint=1, state="off")
    request("/power", 403, power, "https://example.invalid")
    request("/pair", 403, power)
    request("/mcp", 403, power)
    check_light("on")
    request("/power", 303, power)
    check_light("off")
    request("/demo/press", 303, dict(csrf=token, node=3, button=2))
    check_light("on")
    mesh, _ = request("/mesh")
    assert "mesh-plot" in mesh and "Sample map" in mesh and "Start live" not in mesh
    rules, _ = request("/rules")
    assert "Demo mode" in rules and "/settings#notifications" not in rules
    # Preview without saving, then reuse the normal versioned editor on save.
    catalog = re.search(r'name="catalog" value="([a-f0-9]{16})"', rules)[1]
    event = re.search(r'<option value="(\d+)">Press Button 1 once on BILRESA dual button</option>', rules)[1]
    fields = dict(csrf=token, id="", version="", catalog=catalog, event=event)
    request("/rules/compose", 403, dict(fields, csrf="wrong"))
    actions, _ = request("/rules/compose", 200, fields)
    choice = re.search(r'<option value="(off-\d+)">Turn off Closet light</option>', actions)[1]
    assert 'name="delay"' not in actions and 'name="message"' not in actions
    draft = dict(fields, power=choice, name="Evening & rest")
    request("/rules/draft", 400, dict(draft, save="true"))
    request("/rules/draft", 422, dict(draft, power="on-99"))
    preview, _ = request("/rules/draft", 200, draft)
    assert "Review rule" in preview and "Evening &amp; rest" in preview
    assert "Evening &amp; rest" not in request("/rules")[0]
    rule = html_text.unescape(re.search(r'name="rule" value="([^"]+)"', preview)[1])
    save = dict(csrf=token, id="", version="", catalog=catalog, rule=rule)
    request("/rules/json", 303, save, destination="/rules?result=saved")
    assert "Evening &amp; rest" in request("/rules")[0]
    check_light("on")
    request("/demo/press", 303, dict(csrf=token, node=7, button=1))
    check_light("off")
    for route in ("/backup/export", "/gateway/check", "/gateway/install", "/gateway/stop", "/pair/scan"):
        request(route, 403, dict(csrf=token))
    assert 'action="/auth/' not in request("/settings")[0]
    _, expired = request("/setup", 303)
    assert "Max-Age=0" in expired
    session = ""
    assert "No USB stick detected" in request("/")[0]
    request("/power", 403, power)


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("engine", choices=("docker", "podman"))
    cli.add_argument("image")
    args = cli.parse_args()
    engine = [args.engine]
    if args.engine == "podman":
        engine.append("--remote=false")

    def run(*cmd):
        return subprocess.check_output([*engine, *cmd], text=True, timeout=40).strip()

    def port(cid):
        mapping = run("port", cid, "5580/tcp")
        assert re.fullmatch(r"127\.0\.0\.1:\d+", mapping), mapping
        return int(mapping.rsplit(":", 1)[1])

    # Do not supply an entrypoint or subcommand. Test exactly what a first
    # visit sees, with no hardware, privileges or private volumes attached.
    flags = ["--pull=never", "--read-only", "--cap-drop", "ALL", "--publish", "127.0.0.1::5580"]
    if args.engine == "podman":
        flags.append("--network=slirp4netns")
    cid = run("run", "--detach", *flags, args.image)
    assert re.fullmatch("[0-9a-f]{64}", cid)
    try:
        exercise(port(cid))
        run("kill", "--signal=INT", cid)
        for _ in range(40):
            if run("inspect", "--format", "{{.State.Running}}", cid) == "false":
                break
            time.sleep(0.1)
        else:
            raise RuntimeError("The foreground dashboard must stop with Ctrl+C.")
        assert run("inspect", "--format", "{{.State.ExitCode}}", cid) == "0"
    finally:
        run("rm", "--force", cid)

    # The installed launcher closes this input pipe when the radio returns.
    with tempfile.TemporaryDirectory() as tmp:
        record = Path(tmp) / "id"
        command = [*engine, "run", "--cidfile", record, "--interactive", *flags, args.image, "radio-wait"]
        with subprocess.Popen(command, stdin=subprocess.PIPE) as child:
            try:
                for _ in range(100):
                    if record.exists() and re.fullmatch("[0-9a-f]{64}", record.read_text().strip()):
                        break
                    if child.poll() is not None:
                        raise RuntimeError("Waiting page stopped before startup.")
                    time.sleep(0.1)
                else:
                    raise RuntimeError("Waiting page did not start.")
                cid = record.read_text().strip()
                for _ in range(100):
                    if run("inspect", "--format", "{{.State.Running}}", cid) == "true":
                        break
                    time.sleep(0.1)
                exercise(port(cid), child.stdin)
                child.stdin.close()
                assert child.wait(timeout=12) == 0
            finally:
                if record.exists() and re.fullmatch("[0-9a-f]{64}", record.read_text().strip()):
                    run("rm", "--force", record.read_text().strip())
                if child.poll() is None:
                    child.terminate()
    # Prove the TUN-independent path binds only loopback. Use a private
    # namespace for the test, even if a real gateway runs on this computer.
    cid = run("run", "--detach", "--interactive", "--pull=never", "--network=none",
              "--user=65534:65534", "--read-only", "--cap-drop", "ALL",
              "--security-opt=no-new-privileges", args.image, "radio-wait", "--loopback")
    assert re.fullmatch("[0-9a-f]{64}", cid)
    try:
        for _ in range(40):
            listeners = [line.split()[1] for line in run("exec", cid, "cat", "/proc/net/tcp").splitlines()[1:]
                         if line.split()[3] == "0A"]
            if listeners:
                break
            time.sleep(0.1)
        assert listeners == [f"0100007F:{5580:04X}"], listeners
    finally:
        run("rm", "--force", cid)

    # Managed startup must reject a missing state mount before it can start
    # the router. Never fall back to a fresh setup from that command.
    managed = subprocess.run([*engine, "run", "--rm", "--pull=never", "--network=none",
                              "--cap-drop", "ALL", args.image, "container-start"],
                             capture_output=True, timeout=30)
    assert managed.returncode == 78, managed.returncode
    print("Image passed setup, samples, Ctrl+C, hardware status and missing-state checks.")


if __name__ == "__main__":
    main()
