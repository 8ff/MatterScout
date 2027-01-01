#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Exercise the host launcher with a fake radio, Podman, BlueZ and dashboard.
# No access to the machine's Podman store, serial devices or gateway state.
set -euo pipefail
cd "$(dirname -- "$0")/.."
bash -n deploy/matterscout
python3 -I - <<'PY'
import fcntl
import hashlib
import http.server
import json
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import threading
import time

if os.geteuid() == 0:
    raise SystemExit("Run as a regular user, just like the rootless launcher.")

class SignIn(http.server.BaseHTTPRequestHandler):
    body = b'<input id="login-code">'

    def do_GET(self):
        assert self.path == "/" and "Authorization" not in self.headers
        self.send_response(200)
        self.end_headers()
        self.wfile.write(self.body)

    def log_message(self, *args):
        pass

PODMAN = r'''#!/usr/bin/env python3
import json, os, pathlib, sys, time
root = pathlib.Path.home()
args = sys.argv[1:]
assert args.pop(0) == "--remote=false"
assert "CONTAINER_HOST" not in os.environ
cid = "a" * 64
record = root / "container"
mode = os.environ.get("SIM", "")
cmd = args.pop(0)
if mode == "cleanup":
    # Recovery has no installed image, old router or radio to inspect.
    assert cmd in ("info", "container", "rm")
    assert "matter-gw-otbr" not in args
if cmd == "info":
    print("false crun" if mode == "rootful" else "true crun")
elif cmd == "image":
    if args[0] == "inspect" and mode == "managed":
        print("1.0.0")
    else:
        assert args == ["exists", "b" * 64]
elif cmd == "container":
    if args[0] == "exists":
        if mode == "uncertain":
            sys.exit(125)
        sys.exit(0 if (mode == "legacy" if args[1] == "matter-gw-otbr" else record.exists()) else 1)
    if args[-1] == "matter-gw-otbr":
        print("true")
    else:
        assert args[-1] in (cid, "matterscout")
        print(json.dumps([json.loads(record.read_text())]))
elif cmd == "run" and mode in ("setup", "import"):
    assert "--rm" in args and "--log-driver=none" in args
    host, dest = args[args.index("--volume") + 1].split(":")
    work = pathlib.Path(host)
    assert dest == "/work" and work.parent == root / ".local/share/matterscout"
    if mode == "setup":
        assert args[-2:] == ["import", "--first-start"]
        (work / ".create-new").touch()
    else:
        assert args[-3:] == ["import", "/work/backup.tar.age", "--passphrase-stdin"]
        assert "--network=none" in args
        (work / "state/otbr/thread").mkdir(parents=True)
        (work / "state/native").mkdir()
        (work / "state/native/identity.bin").write_bytes(b"fixture")
elif cmd == "run":
    if (root/"tun").exists():
        assert args[-2:] == ["b" * 64, "radio-wait"] and "--network=slirp4netns" in args
        assert args[args.index("--publish")+1] == "0.0.0.0:5580:5580"
    else:
        assert args[-3:] == ["b" * 64, "radio-wait", "--loopback"]
        assert "--network=host" in args and "--publish" not in args and "--user=65534:65534" in args
    for flag in ("--interactive", "--rm", "--read-only",
                 "--pull=never", "--http-proxy=false", "--cap-drop=all", "--security-opt=no-new-privileges"):
        assert flag in args
    assert not any(flag in args for flag in ("--volume", "--device", "--name", "--env"))
    while issue := sys.stdin.buffer.read(1):
        assert issue in (b"M", b"D", b"A", b"T")
        (root / "waiting").write_bytes(issue)
    (root / "waiting").unlink()
elif cmd == "create":
    assert args.pop() == "container-start"
    assert "--pull=never" in args and args[-1] == "b" * 64
    def values(flag):
        return [args[i+1] for i, arg in enumerate(args) if arg == flag]
    address = "127.0.0.1" if mode in ("local", "custom", "port80") else "0.0.0.0"
    publishing = [address + ":5580:5580"]
    if mode == "custom":
        publishing.append("0.0.0.0:9123:5581")
    if mode == "port80":
        publishing.append("127.0.0.1:5581:5581")
    assert values("--publish") == publishing
    assert values("--group-add") == ["keep-groups"]
    assert values("--workdir") == ["/work"]
    assert not values("--env") and not any("INITIALIZE" in arg for arg in args)
    assert not record.exists()
    assert len(values("--device")) == 2 and values("--device")[0].endswith(":/dev/slzb07")
    assert all(d.startswith(str(root)) for d in values("--device"))
    labels = dict(pair.split("=",1) for pair in values("--label"))
    mounts = []
    for spec in values("--volume"):
        host, dest, *opts = spec.split(":")
        assert host.startswith(str(root)) and pathlib.Path(host).exists()
        mounts.append(dict(Type="bind",Source=host,Destination=dest,RW="ro" not in opts))
    control = [mount for mount in mounts if mount["Destination"] == "/host/control"]
    assert bool(control) == (mode == "managed")
    if control:
        assert len(control) == 1 and not control[0]["RW"]
        assert pathlib.Path(control[0]["Source"]).is_socket()
    net, = [a.split("=", 1)[1] for a in args if a.startswith("--network=")]
    assert "enable_ipv6=true" in net
    assert labels["io.matterscout.listen"] == ("local" if mode == "local" else "all")
    assert "port_handler=slirp4netns" in net
    assert labels["io.matterscout.port"] == {"custom":"9123", "port80":"80"}.get(mode, "5580")
    ports = {}
    for binding in publishing:
        ip, port, internal = binding.split(":")
        ports[internal + "/tcp"] = [{"HostIp": ip, "HostPort": port}]
    info = dict(Name="matterscout",Id=cid,Image=args[-1],Config=dict(Labels=labels),
                Mounts=mounts,State=dict(Running=False),
                HostConfig=dict(NetworkMode=net,PortBindings=ports))
    record.write_text(json.dumps(info))
    if mode == "interrupted":
        (root / "creating").touch()
        time.sleep(0.4)
    print(cid)
elif cmd == "exec":
    if os.isatty(0) and os.isatty(1) and ("pair" in args or "set-key" in args):
        assert args.pop(1) == "-t"
    assert args[:5] == ["-i","--workdir","/work",cid,"/usr/local/bin/matterscout"]
    if args[5:] == ["mcp"]:
        sys.stdout.buffer.write(sys.stdin.buffer.read())
    else:
        print(json.dumps(args[5:]))
elif cmd == "start":
    assert args == ["--attach","--sig-proxy=false",cid]
    obj = json.loads(record.read_text())
    obj["State"]["Running"] = True
    record.write_text(json.dumps(obj))
    (root / "started").touch()
    if mode in ("exit", "managed", "local", "custom", "port80"):
        sys.exit(78)
    while record.exists():
        time.sleep(0.02)
elif cmd in ("stop","rm"):
    assert args[-1] == cid and "--force" not in args
    obj = json.loads(record.read_text())
    if cmd == "stop":
        obj["State"]["Running"] = False
        record.write_text(json.dumps(obj))
    else:
        assert args == ["--ignore", cid]
        assert not obj["State"]["Running"]
        record.unlink()
else:
    raise AssertionError(cmd)
'''

PROXY = r'''#!/usr/bin/env python3
import os, pathlib, signal, socket, sys
flag, address, path, *args = sys.argv[1:]
assert flag == "--fd=1" and address.endswith("/system_bus_socket")
assert args == ["--filter","--talk=org.bluez"]
s = socket.socket(socket.AF_UNIX)
s.bind(path)
s.listen()
(pathlib.Path.home() / "proxy").write_text(str(os.getpid()))
os.write(1, b"x")
signal.pause()
'''

with tempfile.TemporaryDirectory(prefix="ms-test-") as temp, http.server.HTTPServer(("127.0.0.1", 0), SignIn) as dashboard:
    threading.Thread(target=dashboard.serve_forever, daemon=True).start()
    root = Path(temp)
    runtime = root / "runtime"
    runtime.mkdir()
    base = root / ".local/share/matterscout"
    base.mkdir(parents=True, mode=0o700)
    state = base / "state"
    pin = base / "image-id"
    pin.write_text("sha256:" + "b"*64 + "\n")
    radio = root / "usb-SMLIGHT_SMLIGHT_SLZB-07_fixture"
    radio.symlink_to("/dev/null")
    (root / "tun").symlink_to("/dev/null")
    launcher = Path("deploy/matterscout").read_text()
    for orig, fake in [
        ("/dev/serial/by-id/", temp + "/"),
        ("/dev/net/tun", temp + "/tun"),
        ("/run/dbus/system_bus_socket", temp + "/system_bus_socket"),
        ('HTTPConnection("127.0.0.1", 5580,', f'HTTPConnection("127.0.0.1", {dashboard.server_port},'),
    ]:
        assert orig in launcher
        launcher = launcher.replace(orig, fake)
    for name, source in [("podman", PODMAN), ("xdg-dbus-proxy", PROXY), ("matterscout", launcher)]:
        (root/name).write_text(source)
        (root/name).chmod(0o700)
    env = dict(HOME=temp, XDG_RUNTIME_DIR=str(runtime), CONTAINER_HOST="unused",
               PATH=temp+":/usr/bin:/bin")
    entry = str(root / "matterscout")
    record = root / "container"

    def run(*args, rc=0, data=b"", mode="", restore=False):
        result = subprocess.run([entry,*args], env=dict(env,SIM=mode), input=data,
                                capture_output=True, timeout=8)
        assert result.returncode == rc, (args,result.returncode,result.stderr)
        if args == ("ready",):
            assert not result.stdout and not result.stderr
        if restore:
            assert b"Restore" in result.stderr
        return result.stdout

    def restart():
        (root/"started").unlink(missing_ok=True)
        run("start", rc=78, mode="exit")
        assert (root/"started").exists()
        assert not record.exists() and not list(runtime.iterdir())

    help_text = run("--help")
    assert b"Usage" in help_text and b"cleanup-stopped" not in help_text
    assert b"80" in run("listen", "--help")
    for bad in (("other",), ("all", "8081"), ("local", "22"), ("all", "0"), ("local", "01"), ("all", "80", "extra")):
        run("listen", *bad, rc=1)
    assert b"flash" in help_text and b"--check" in run("flash", "--help")
    for bad in (("--yes",), ("--force",), ("--device", "/dev/other"), ("--check", "extra")):
        run("flash", *bad, rc=1)
    run("exec", "sh", rc=2)
    run("init", rc=2)
    run("cleanup-stopped", "extra", rc=1)
    run("cleanup-stopped", mode="cleanup")
    run("cleanup-stopped", mode="uncertain", rc=1)
    run("ready", rc=1)
    pin.write_text("localhost/matterscout:latest")
    run("start", rc=1)
    run("cleanup-stopped", rc=1)
    pin.write_text("sha256:" + "b"*64 + "\n")
    run("start", rc=78, restore=True)
    assert not state.exists()
    wrong = root / "not-the-gateway"
    wrong.mkdir(mode=0o700)
    wrong.chmod(0o750)
    state.symlink_to(wrong)
    run("start", rc=78, restore=True)
    state.unlink()
    assert not list(wrong.iterdir()) and (wrong.stat().st_mode & 0o777) == 0o750
    state.mkdir(mode=0o700)
    otbr = state/"otbr"
    run("start", rc=78, restore=True)
    assert not list(state.iterdir())
    otbr.symlink_to(wrong)
    run("start", rc=78, restore=True)
    otbr.unlink()
    otbr.mkdir(mode=0o700)
    otbr.chmod(0o750)
    run("start", rc=78, restore=True)
    assert (otbr.stat().st_mode & 0o777) == 0o750
    otbr.chmod(0o700)
    assert not (root/"proxy").exists()
    run("start", rc=1, mode="legacy")
    run("start", rc=1, mode="uncertain")
    preference = state / "dashboard-listen"
    preference.symlink_to("missing")
    run("start", rc=78)
    preference.unlink()
    preference.write_text("all\nlocal")
    preference.chmod(0o600)
    run("start", rc=78)
    preference.write_text("local\n")
    run("start", rc=78, mode="local")
    assert (root/"started").exists() and not record.exists()
    (root/"started").unlink()
    for value in ["all 8081", "local 0", "all 65536", "local 22", "all 80\nextra"]:
        preference.write_text(value)
        run("start", rc=78)
        assert not (root/"started").exists()
    preference.write_text("all 9123\n")
    run("start", rc=78, mode="custom")
    assert (root/"started").exists() and not record.exists()
    (root/"started").unlink()
    preference.write_text("all")
    preference.chmod(0o644)
    run("start", rc=78)
    preference.chmod(0o600)
    restart()
    preference.unlink()
    (root/"started").unlink()
    (root/"proxy").unlink()
    extra = root / "usb-SMLIGHT_SMLIGHT_SLZB-07_second"
    # No state, proxy or gateway is attached to the temporary waiting page.
    radio.unlink()
    for reconnect in (False, True):
        if not reconnect:
            (root/"tun").unlink()
        with subprocess.Popen([entry,"start"], env=dict(env,SIM="exit"), start_new_session=True) as p:
            def wait_for_issue(code):
                notice = root / "waiting"
                for _ in range(300):
                    if notice.exists() and notice.read_text() == code:
                        break
                    assert p.poll() is None
                    time.sleep(0.02)
                else:
                    raise AssertionError("No waiting page for " + code)
                assert not record.exists() and not (root/"proxy").exists()
            try:
                wait_for_issue("M")
                assert not record.exists() and not list(runtime.iterdir())
                run("ready", rc=1)
                if reconnect:
                    radio.touch()
                    wait_for_issue("A")
                    extra.symlink_to("/dev/null")
                    wait_for_issue("D")
                    radio.unlink()
                    extra.unlink()
                    radio.symlink_to("/dev/null")
                    (root/"tun").unlink()
                    wait_for_issue("T")
                    (root/"tun").symlink_to("/dev/null")
                else:
                    (root/"tun").symlink_to("/dev/null")
                    p.terminate()
                assert p.wait(timeout=7) == (78 if reconnect else 0)
                assert not (root/"waiting").exists()
                assert (root/"started").exists() == reconnect
                assert not record.exists() and not list(runtime.iterdir())
            finally:
                if p.poll() is None:
                    os.killpg(p.pid, signal.SIGKILL)
    # A cancelled or staged initial setup must never authorize a network.
    awaiting = state/".awaiting-setup"
    awaiting.mkdir(mode=0o700)
    cancelled = subprocess.run([entry, "start"], env=env, capture_output=True, timeout=10)
    assert cancelled.returncode == 78 and b"setup" in cancelled.stderr
    assert awaiting.exists() and not (state/".starting").exists()
    # Only standalone setup and import should print manual service steps.
    pending = state/".starting"
    (base/"install.lock").touch(mode=0o600)
    start_command = b"systemctl --user daemon-reload && systemctl --user enable --now matterscout.service"
    for direct in (True, False):
        args = [entry, "setup"]
        if direct:
            args = ["bash", "-ec", 'exec 8<"$HOME/.local/share/matterscout/install.lock"; '
                    'flock -n 8; exec "$1" setup', "installer", entry]
        master, slave = os.openpty()
        try:
            setup = subprocess.run(args, env=dict(env,SIM="setup"), stdin=subprocess.DEVNULL,
                                   stdout=subprocess.PIPE, stderr=slave, timeout=8, check=True)
        finally:
            os.close(master)
            os.close(slave)
        assert (start_command in setup.stdout) == (not direct)
        assert (b"~/.local/bin/matterscout login" in setup.stdout) == (not direct)
        assert pending.is_dir() and not awaiting.exists()
        if direct:
            pending.rename(awaiting)
    restart()
    assert pending.is_dir() and not list(pending.iterdir())
    pending.rmdir()
    restart()
    assert not pending.exists()
    thread = state / "otbr/thread"
    thread.mkdir()
    restart()
    assert not pending.exists()
    pin.write_text("b"*64)
    (state/"native").mkdir()
    restart()
    assert not pending.exists()
    # A user unit receives only this launch's read-only control socket.
    # Test both the installation receipt and helper cleanup with mock services.
    manager = root / "systemctl"
    manager.write_text('#!/bin/sh\nset -eu\ncat "$HOME/unit.pid"\n')
    manager.chmod(0o700)
    transient = root / "systemd-run"
    transient.write_text("#!/bin/sh\nexit 99\n")
    transient.chmod(0o700)
    unit = root / ".config/systemd/user/matterscout.service"
    installed = root / ".local/bin/matterscout"
    updater = base / "update.py"
    flasher = base / "flash.py"
    for source, path in ((Path(entry), installed), (Path("deploy/update.py"), updater),
                         (Path("deploy/flash.py"), flasher),
                         (Path("deploy/matterscout.service"), unit)):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(source.read_bytes())
    installed.chmod(0o700)
    receipt = base / "installed.sha256"
    def sign_fixture():
        receipt.write_text("".join(f"{hashlib.sha256(f.read_bytes()).hexdigest()}  {f}\n"
                                   for f in (installed, unit, pin, updater, flasher)))

    # No real USB access. The stand-in checks both locks across exec.
    flasher.write_text("""import os, sys
assert sys.flags.isolated
assert sys.argv[1:] == ["--check"]
assert os.path.samefile(8, os.path.join(os.path.dirname(__file__), "install.lock"))
assert os.path.samefile(9, os.path.dirname(__file__))
print("probe")
""")
    sign_fixture()
    assert run("flash", "--check") == b"probe\n"
    for path in (base, base / "install.lock"):
        held = os.open(path, os.O_RDONLY)
        try:
            fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
            assert not run("flash", "--check", rc=1)
        finally:
            os.close(held)
    flasher.write_bytes(Path("deploy/flash.py").read_bytes())
    assert not run("flash", "--check", rc=1)
    sign_fixture()
    assert not run("flash", rc=1, data=b"FLASH\n")
    unit_env = dict(env, SIM="managed", INVOCATION_ID="e" * 32)
    managed = ["bash", "-c", 'echo $$ > "$HOME/unit.pid"; exec "$1" start', "fixture", str(installed)]
    result = subprocess.run(managed, env=unit_env, capture_output=True, timeout=15)
    assert result.returncode == 78, result.stderr
    assert not record.exists() and not list(runtime.iterdir())
    # The receipt stores the literal install paths, even when the data
    # resides on another volume and Podman sees its canonical location.
    storage = root / "alternate-storage"
    base.parent.rename(storage)
    base.parent.symlink_to(storage)
    result = subprocess.run(managed, env=unit_env, capture_output=True, timeout=15)
    assert result.returncode == 78, result.stderr
    assert not record.exists() and not list(runtime.iterdir())
    updater.write_text("raise AssertionError()\n")
    result = subprocess.run(managed, env=unit_env, capture_output=True, timeout=15)
    assert result.returncode == 1 and b"edited" in result.stderr
    assert not record.exists() and not list(runtime.iterdir())
    base.parent.unlink()
    storage.rename(base.parent)
    # A stop during container creation must not leave anything running.
    with subprocess.Popen([entry,"start"], env=dict(env,SIM="interrupted")) as creating:
        for _ in range(300):
            if (root/"creating").exists() or creating.poll() is not None:
                break
            time.sleep(0.02)
        creating.terminate()
        assert creating.wait(timeout=5) == 0 and (root/"creating").exists()
        assert not record.exists() and not list(runtime.iterdir())

    for lost_proxy in [False, True]:
        (root/"started").unlink()
        with subprocess.Popen([entry,"start"], env=env, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, start_new_session=True) as p:
            try:
                for _ in range(300):
                    if (root/"started").exists() or p.poll() is not None:
                        break
                    time.sleep(0.02)
                assert (root/"started").exists() and p.poll() is None
                if lost_proxy:
                    os.kill(int((root/"proxy").read_text()), signal.SIGTERM)
                    assert p.wait(timeout=5) == 1
                    continue
                run("start",rc=1)
                run("cleanup-stopped",rc=1)
                pending.mkdir(mode=0o700)
                assert not run("ready")
                for cmd in ("login", "invite", "mcp", "nodes", "pair"):
                    assert not run(cmd, rc=1)
                pending.rmdir()
                SignIn.body = b"unrelated"
                assert not run("ready",rc=1)
                assert json.loads(run("login")) == ["auth","login"]
                assert json.loads(run("invite","Test helper")) == ["auth","invite","Test helper"]
                for cmd in ("status","pair","nodes","rule","watch","power","read","refresh","scan","registrations"):
                    assert json.loads(run(cmd,"--help")) == [cmd,"--help"]
                master, slave = os.openpty()
                try:
                    for args in (["pair", "--help"], ["mcp", "--help"], ["auth", "set-key", "fixture"]):
                        subprocess.run([entry, *args], env=env, stdin=slave, stdout=slave,
                                       timeout=6, check=True)
                        assert json.loads(os.read(master, 256)) == args
                    redirected = subprocess.run([entry, "auth", "set-key", "fixture"], env=env,
                                                stdin=slave, capture_output=True, timeout=6)
                    assert redirected.returncode == 1 and b"hidden" in redirected.stderr and not redirected.stdout
                finally:
                    os.close(master)
                    os.close(slave)
                assert json.loads(run("auth", "set-key", "fixture")) == ["auth", "set-key", "fixture"]
                payload = b'{"jsonrpc":"2.0","id":1,"method":"ping"}\n'
                assert run("mcp", data=payload) == payload
                original = record.read_text()
                for fault in [
                    lambda c: c["Config"]["Labels"].clear(),
                    lambda c: c["Mounts"][0].update(Source=temp),
                    lambda c: c["HostConfig"]["PortBindings"].clear(),
                    lambda c: c.update(Image="e"*64),
                    lambda c: c.update(Id="not-an-id"),
                ]:
                    bad = json.loads(original)
                    fault(bad)
                    record.write_text(json.dumps(bad))
                    assert not run("login", rc=1)
                record.write_text(original)
                p.terminate()
                assert p.wait(timeout=5) == 0
            finally:
                if p.poll() is None:
                    os.killpg(p.pid, signal.SIGKILL)
                assert not record.exists() and not list(runtime.iterdir()), p.stderr.read()
    # A matching, stopped instance is stale. Live and unrelated instances
    # must be left alone even when the original launcher has gone away.
    record.write_text(original)
    run("start",rc=1)
    run("cleanup-stopped",rc=1)
    assert record.read_text() == original
    stopped = json.loads(original)
    stopped["State"]["Running"] = False
    stopped["Config"]["Labels"]["io.matterscout.managed"] = "0"
    record.write_text(json.dumps(stopped))
    run("start",rc=1)
    run("cleanup-stopped",rc=1)
    assert json.loads(record.read_text()) == stopped
    stopped["Config"]["Labels"]["io.matterscout.managed"] = "1"
    record.write_text(json.dumps(stopped))
    restart()
    # Recover a stopped gateway before replacing the pin, even if the old
    # image and USB radio have disappeared. Reject pin or mount mismatches.
    radio.unlink()
    (root/"proxy").unlink()
    record.write_text(json.dumps(stopped))
    run("cleanup-stopped", mode="rootful", rc=1)
    pin.write_text("e"*64)
    run("cleanup-stopped", mode="cleanup", rc=1)
    assert json.loads(record.read_text()) == stopped
    pin.write_text("b"*64)
    for fault in [
        lambda c: c["Mounts"][1].update(Source=temp),
        lambda c: c["HostConfig"]["PortBindings"].clear(),
        lambda c: c["State"].update(Paused=True),
        lambda c: c["Config"]["Labels"].pop("io.matterscout.instance"),
    ]:
        bad = json.loads(json.dumps(stopped))
        fault(bad)
        record.write_text(json.dumps(bad))
        run("cleanup-stopped", mode="cleanup", rc=1)
        assert json.loads(record.read_text()) == bad
    record.write_text(json.dumps(stopped))
    lock = os.open(base, os.O_RDONLY | os.O_DIRECTORY)
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        run("cleanup-stopped", mode="cleanup", rc=1)
        assert json.loads(record.read_text()) == stopped
    finally:
        os.close(lock)
    assert not run("cleanup-stopped", mode="cleanup")
    assert not record.exists() and not (root/"proxy").exists()
    # A completed installation must remain missing if its data disappears.
    state.rename(base/"disconnected")
    run("start", rc=78, restore=True)
    assert not state.exists()
    archive = root / "fixture.age"
    archive.write_bytes(b"fixture")
    instructions = run("import", str(archive), "--passphrase-stdin", mode="import")
    assert start_command in instructions and b"~/.local/bin/matterscout login" in instructions
    assert (state / "native/identity.bin").read_bytes() == b"fixture"
    dashboard.shutdown()
print("Launcher passed startup, state, ownership, command, readiness and shutdown checks.")
PY
