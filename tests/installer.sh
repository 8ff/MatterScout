#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Exercise a temporary installer against a private HOME, PATH and fake devices.
set -euo pipefail
cd "$(dirname -- "$0")/.."
python3 -I - <<'PY'
import fcntl
import hashlib
import io
import os
from pathlib import Path
import stat
import subprocess
import tarfile
import tempfile

if os.geteuid() == 0:
    raise SystemExit("Run as a regular user, just like the installer.")

# PATH contains only these stubs and an explicit set of file utilities. No
# fallback to the host's service manager, Podman, Bluetooth or package manager.
STUB = r'''#!/usr/bin/env bash
set -eu
cmd=${0##*/}
printf '%s %s\n' "$cmd" "$*" >> "$LOG"
case "$cmd" in
    uname)
        case $FAULT in arm64) echo 'Linux aarch64' ;; armhf) echo 'Linux armv7l' ;; *) echo 'Linux x86_64' ;; esac ;;
    getconf) if [[ $FAULT == compat ]]; then echo 32; else echo 64; fi ;;
    busctl) echo 'b true' ;;
    loginctl) echo no ;;
    python3) # Version and port probes, without opening a socket.
        if [[ $* == *sys.version_info* ]]; then [[ $FAULT != python ]]
        else [[ $* == *SO_REUSEADDR*5580*'s.listen()'* && $FAULT != busy ]]; fi ;;
    systemctl)
        [[ $1 == --user ]]
        pin=$HOME/.local/share/matterscout/image-id
        if [[ -f $pin ]]; then pin=$(<"$pin"); else pin=none; fi
        case "$2" in
            show-environment) ;;
            show)
                if [[ $3 == --property=ActiveState ]]; then
                    if [[ $FAULT == changing ]]; then echo activating
                    elif [[ $FAULT == stopped && -e $TMPDIR/built ]]; then rm "$TMPDIR/built"; echo inactive
                    elif [[ -f $ACTIVE ]]; then echo active
                    else echo inactive; fi
                elif [[ $3 == --property=InvocationID ]]; then
                    if [[ $FAULT == replaced ]]; then printf '%032d\n' 2; else printf '%032d\n' 1; fi
                elif [[ $FAULT == other ]]; then echo '/other/matterscout.service'
                elif [[ -f $UNIT ]]; then echo "$UNIT"; fi ;;
            is-active) [[ -f $ACTIVE ]] ;;
            is-failed) [[ $FAULT == failed ]] ;;
            daemon-reload|stop|start|restart|enable)
                printf '@%s:%s\n' "$2" "${pin:0:1}" >> "$LOG" ;;
            *) exit 99 ;;
        esac
        case "$2" in
            daemon-reload)
                if [[ $FAULT == reload && $pin == "$IMAGE" ]]; then exit 1; fi ;;
            stop)
                rm -f -- "$ACTIVE"
                if [[ $FAULT == stop-error ]]; then exit 1; fi
                if [[ $FAULT == term-stop ]]; then
                    [[ $PPID == "$MOCK_INSTALLER_PID" ]]
                    kill -TERM "$MOCK_INSTALLER_PID"
                fi ;;
            start|restart)
                [[ -f $UNIT && -x $LAUNCHER ]]
                printf '%s\n' "$pin" > "$ACTIVE"
                # A command can fail even if systemd already started the unit.
                if [[ $FAULT == hup-start && $pin == "$IMAGE" ]]; then
                    [[ $PPID == "$MOCK_INSTALLER_PID" ]]
                    kill -HUP "$MOCK_INSTALLER_PID"
                fi
                if [[ $FAULT == start && $pin == "$IMAGE" ]]; then exit 1; fi ;;
            enable)
                [[ $3 == matterscout.service && -f $ACTIVE && $(<"$ACTIVE") == "$pin" ]]
                if [[ $FAULT == enable && $pin == "$IMAGE" ]]; then exit 1; fi ;;
        esac ;;
    podman)
        [[ $1 == --remote=false && ! -v CONTAINER_HOST && ! -v CONTAINER_CONNECTION ]]
        shift
        case "$1" in
            info)
                if [[ $FAULT == runtime ]]; then echo 'true runc'; else echo 'true crun'; fi ;;
            container)
                [[ ${!#} == matter-gw-otbr ]]
                case "$2" in
                    exists)
                        if [[ $FAULT == uncertain ]]; then exit 125; fi
                        [[ $FAULT == legacy ]] ;;
                    inspect) echo true ;;
                    *) exit 99 ;;
                esac ;;
            build)
                context=${!#}
                [[ $context == "$TMPDIR"/* && -f $context/Containerfile ]]
                if [[ -e Cargo.toml ]]; then
                    [[ " $* " == *" --network=slirp4netns "* ]]
                    [[ -f $context/src/main.rs && -f $context/tools/rust_notices.py ]]
                    [[ -f $context/src/native/web/tests/fixture.rs && -f $context/src/native/dashboard/test.css ]]
                    [[ -f $context/src/native/trust/production-paa.bin && -f $context/deploy/notices/LICENSE.cJSON ]]
                    [[ ! -e $context/src/.env && ! -e $context/src/native/backup ]]
                    [[ ! -e $context/src/native/debug.log && ! -e $context/src/native/trust/private.der ]]
                    [[ ! -e $context/deploy/notices/.env && ! -e $context/deploy/notices/LICENSE.key ]]
                else
                    [[ " $* " == *" --network=none "* && " $* " == *" --http-proxy=false "* ]]
                    if [[ $FAULT == build ]]; then echo 'image build failed' >&2; exit 125; fi
                    echo 'builder progress' >&2
                    [[ -x $context/payload/usr/local/libexec/matter-gw && ! -e $context/src ]]
                    [[ $(stat -c %a "$context") == 700 ]]
                    for part in usr usr/local usr/local/libexec usr/local/libexec/matter-gw; do
                        [[ $(stat -c %a "$context/payload/$part") == 755 ]]
                    done
                fi
                [[ ! -e $context/state && ! -e $context/.env && ! -e $context/.git ]]
                if [[ $FAULT == stopped ]]; then touch "$TMPDIR/built"; fi
                while [[ $1 != --iidfile ]]; do shift; done
                printf 'sha256:%s\n' "$IMAGE" > "$2" ;;
            image)
                if [[ $2 == inspect ]]; then
                    [[ $4 == *org.opencontainers.image.version* && $5 == "$IMAGE" ]]
                    echo 0.2.0
                else [[ $2 == exists && $3 == "$IMAGE" && $FAULT != missing ]]; fi ;;
            run)
                [[ $* == *"--cap-drop=all"* && $* == *"--pull=never"* ]]
                if [[ ${!#} == "$IMAGE" ]]; then
                    [[ $* == *"--network=slirp4netns"* && $* == *"--read-only"* ]]
                    [[ $* == *"--publish 127.0.0.1:5580:5580"* ]]
                elif [[ ${!#} == --version ]]; then
                    [[ $* == *"--network=none"* && $* == *"--read-only"* && $* == *"--user=65534:65534"* ]]
                    [[ $* == *"--security-opt=no-new-privileges"* && $FAULT != unprivileged ]]
                else
                    [[ $* == *"--network=none"* && $* == *"$IMAGE check" ]]
                    [[ $FAULT != check ]]
                fi
                [[ $* != *--volume* && $* != *--device* ]] ;;
            tag) [[ $2 == "$IMAGE" && $3 == "localhost/matterscout:$IMAGE" ]] ;;
            *) exit 99 ;;
        esac ;;
    mkdir)
        # Simulate a disk error after creating otbr but before the marker.
        if [[ $FAULT == partial ]]; then
            for arg in "$@"; do
                if [[ $arg == "$HOME/"*/.awaiting-setup ]]; then
                    /usr/bin/mkdir -p -- "${arg%/.awaiting-setup}/otbr"
                    exit 1
                fi
            done
        fi
        exec /usr/bin/mkdir "$@" ;;
    install)
        if [[ $FAULT == stage && ${!#} == "$UNIT."* ]]; then exit 1; fi
        exec /usr/bin/install "$@" ;;
    mv)
        if [[ $FAULT == move && ${!#} == "$UNIT" ]]; then exit 1; fi
        if [[ $FAULT == hup-replace && ${!#} == "$UNIT" ]]; then
            [[ $PPID == "$MOCK_INSTALLER_PID" ]]
            kill -HUP "$MOCK_INSTALLER_PID"
        fi
        # A restore created its destination after the installer's preflight.
        if [[ $FAULT == arrival && ${!#} == "$HOME/.local/share/matterscout/state" ]]; then
            /usr/bin/mkdir -m 700 -- "${!#}"
        fi
        exec /usr/bin/mv "$@" ;;
    *) echo "Unexpected command: $cmd" >&2; exit 99 ;;
esac
'''

LAUNCHER = r'''#!/usr/bin/env bash
set -eu
printf 'launcher %s\n' "$*" >> "$LOG"
base=$HOME/.local/share/matterscout
pin=$(<"$base/image-id")
case $1 in
    cleanup-stopped)
        [[ $0 == *deploy/matterscout && ! -e $ACTIVE ]]
        exec 9<"$base"
        flock -n 9
        printf '@cleanup:%s\n' "${pin:0:1}" >> "$LOG"
        [[ $FAULT != cleanup ]] ;;
    setup)
        [[ -d $base/state/.awaiting-setup && ! -e $ACTIVE && $FAULT != wizard ]]
        mv -T "$base/state/.awaiting-setup" "$base/state/.starting" ;;
    ready) [[ -f $ACTIVE && $(<"$ACTIVE") == "$pin" && $FAULT != failed && $FAULT != timeout ]] ;;
    login) [[ -t 1 ]] || exit 99; echo 'fixture-login' ;;
    *) exit 99 ;;
esac
'''


def write(path, data="", mode=0o600):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(data)
    path.chmod(mode)


def snapshot(paths):
    return [(p.read_bytes(), stat.S_IMODE(p.stat().st_mode)) for p in paths]


def sequence(calls, *steps):
    """Assert the order of service and cleanup actions, including the pinned image."""
    events = [s[1:] for s in calls.splitlines() if s.startswith("@")]
    pending = iter(events)
    for step in steps:
        assert step in pending, (events, steps)


with tempfile.TemporaryDirectory(prefix="matterscout-installer-") as directory:
    root = Path(directory)
    tmp = root / "tmp"
    tmp.mkdir()
    pkg = root / "extracted package"
    home = root / "test user"
    home.mkdir()
    base = home / ".local/share/matterscout"
    state = base / "state"
    otbr = state / "otbr"
    starting = state / ".starting"
    launcher = home / ".local/bin/matterscout"
    unit = home / ".config/systemd/user/matterscout.service"
    pin = base / "image-id"
    updater = base / "update.py"
    flasher = base / "flash.py"
    receipt = base / "installed.sha256"
    managed = (launcher, unit, pin, updater, flasher, receipt)
    active = root / "active"
    log = root / "calls"
    commands = root / "bin"
    commands.mkdir()
    for cmd in "awk bash cat chmod cmp cp dirname flock gzip mktemp rm rmdir sha256sum stat sync tail tar touch".split():
        (commands / cmd).symlink_to("/usr/bin/" + cmd)
    (commands / "sleep").symlink_to("/usr/bin/true")
    for cmd in (
        "podman systemctl busctl python3 uname getconf mkdir install mv crun newuidmap newgidmap "
        "slirp4netns xdg-dbus-proxy bluetoothctl loginctl"
    ).split():
        write(commands / cmd, STUB, 0o700)

    installer = Path("install.sh").read_text()
    for path, fake in [("/dev/net/tun", "/dev/null"), ("/dev/serial/by-id/", '"$FAKE_RADIOS"/')]:
        assert path in installer
        installer = installer.replace(path, fake)
    entry = pkg / "install.sh"
    write(entry, installer, 0o700)
    write(pkg / "deploy/matterscout", LAUNCHER, 0o755)
    write(pkg / "deploy/update.py", "# fixture updater\n")
    write(pkg / "deploy/flash.py", "# fixture flasher\n")
    write(pkg / "deploy/matterscout.service", "test unit\n")
    build_list = Path(".containerignore").read_text()
    write(pkg / ".containerignore", build_list)
    for line in build_list.splitlines():
        if line.startswith("!"):
            write(pkg / line[1:].replace("*.rs", "fixture.rs").replace("*.css", "test.css"))
    for name in ("src/main.rs .git/config state/private .env src/.env src/native/backup/identity.bin "
                 "src/native/debug.log src/native/trust/private.der deploy/notices/.env "
                 "deploy/notices/LICENSE.key").split():
        write(pkg / name)
    radios = root / "radios"
    radios.mkdir()
    radio = radios / "usb-SMLIGHT_SMLIGHT_SLZB-07_fixture"
    env = dict(PATH=str(commands), HOME=str(home), TMPDIR=str(tmp), LOG=str(log),
               ACTIVE=str(active), UNIT=str(unit), LAUNCHER=str(launcher), FAKE_RADIOS=str(radios),
               CONTAINER_HOST="unused", CONTAINER_CONNECTION="unused")

    def run(*args, image="a", fault="", rc=0, tty=False, script=entry):
        image_id = image * 64
        write(log)
        if tty:
            master, slave = os.openpty()
            os.set_blocking(master, False)
        try:
            result = subprocess.run(
                ["/usr/bin/bash", "-c", 'export MOCK_INSTALLER_PID=$$; exec /usr/bin/bash "$@"',
                 "installer-fixture", script, *args], cwd=root, env=dict(env, IMAGE=image_id, FAULT=fault),
                stdin=slave if tty else subprocess.DEVNULL,
                stdout=slave if tty else subprocess.PIPE, stderr=subprocess.PIPE, timeout=30,
            )
            out = os.read(master, 4096) if tty and result.returncode == 0 else (result.stdout or b"")
        finally:
            if tty:
                os.close(slave)
                os.close(master)
        calls = log.read_text()
        assert result.returncode == rc, (args, fault, result.returncode, result.stderr, calls)
        assert not list(tmp.iterdir()), "temporary files left behind"
        if "--no-start" in args:
            assert not any(s in calls for s in (" start ", " stop ", " enable ", " restart ", "launcher ready"))
        if not tty:
            assert "launcher login" not in calls and b"fixture-login" not in out + result.stderr
        return calls, (out + result.stderr).decode()

    def installed(image):
        assert not any(f.is_symlink() for f in managed)
        expected = "".join(f"{hashlib.sha256(f.read_bytes()).hexdigest()}  {f}\n"
                           for f in (launcher, unit, pin, updater, flasher))
        assert snapshot(managed) == [
            ((pkg / "deploy/matterscout").read_bytes(), 0o755),
            ((pkg / "deploy/matterscout.service").read_bytes(), 0o644),
            ((image * 64 + "\n").encode(), 0o600),
            ((pkg / "deploy/update.py").read_bytes(), 0o600),
            ((pkg / "deploy/flash.py").read_bytes(), 0o600),
            (expected.encode(), 0o600),
        ]
        assert stat.S_IMODE(base.stat().st_mode) == 0o700

    assert "setup dashboard" in run("--help")[1]
    run("--unknown-flag", rc=2)
    run("--update", rc=1)
    run("--update", "a"*64, "0.2.0", rc=1)
    (commands / "newuidmap").unlink()
    assert "uidmap" in run("--check", rc=1)[1]
    write(commands / "newuidmap", STUB, 0o700)
    assert " build " not in run("--check", fault="runtime", rc=1)[0]
    for unsupported in ("armhf", "compat"):
        assert "podman " not in run("--check", fault=unsupported, rc=1)[0]
    assert "Check passed" in run("--check", fault="arm64")[1]
    calls, output = run("--check")
    assert "Check passed" in output and "podman --remote=false build" in calls
    assert all(c not in calls for c in ["systemctl", "busctl", "launcher ", " tag "])
    # No stick in a fresh checkout starts the default image with just its web port.
    calls, output = run()
    assert "No USB stick detected" in output and "http://127.0.0.1:5580/" in output
    assert "--publish 127.0.0.1:5580:5580" in calls
    assert not any(c in calls for c in ["systemctl", "busctl", "launcher ", " tag ", " check"])
    assert not list(home.iterdir())
    link = pkg / "src/linked.rs"
    link.symlink_to("../state/private")
    calls, output = run("--check", rc=1)
    assert "symbolic links" in output and " build " not in calls
    link.unlink()
    # A package contains the executable instead of a Rust manifest.
    (pkg / "Cargo.toml").unlink()
    payload = pkg / "payload/usr/local/libexec/matter-gw"
    write(payload)
    assert " build " not in run("--check", rc=1)[0]
    payload.chmod(0o755)
    assert "image build failed" in run("--check", fault="build", rc=1)[1]
    (commands / "slirp4netns").unlink()
    calls, output = run("--check")
    assert "Check passed" in output and "builder progress" not in output
    write(commands / "slirp4netns", STUB, 0o700)
    payload.chmod(0o700)
    calls, output = run("--check")
    assert "Check passed" in output and "--user=65534:65534" in calls
    assert stat.S_IMODE(payload.stat().st_mode) == 0o700
    write(payload, '#!/usr/bin/env bash\nset -eu\nif [[ ${1:-} == --version ]]; then exit 0; fi\n'
                   '[[ $# == 0 && $PWD == "$TMPDIR"/* && ! -e state ]]\necho setup-page\n', 0o755)
    # Exercise the same self-extracting header as the release with a tiny,
    # inert package. A truncated download must fail before invoking Podman.
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
        for name in ("Containerfile", "install.sh", "deploy", "payload"):
            archive.add(pkg / name, arcname=name)
    body = buffer.getvalue()
    header = Path("deploy/installer-header").read_bytes()
    assert header.endswith(b"\n__MATTERSCOUT_PAYLOAD__\n")
    header = header.replace(b"@PAYLOAD_SHA256@", hashlib.sha256(body).hexdigest().encode())
    package = root / "downloaded installer.run"
    package.write_bytes(header.replace(b"@MACHINE@", b"aarch64") + body)
    assert "Check passed" in run("--check", fault="arm64", script=package)[1]
    assert "podman " not in run("--check", script=package, rc=1)[0]
    header = header.replace(b"@MACHINE@", b"x86_64")
    package.write_bytes(header + body)
    assert "podman " not in run("--check", fault="arm64", script=package, rc=1)[0]
    assert "Check passed" in run("--check", script=package)[1]
    assert "--no-start" in run("--help", script=package)[1]
    for tty in (False, True):
        calls, output = run(script=package, tty=tty)
        assert "No USB stick detected" in output and "setup-page" in output
        assert not any(c in calls for c in ["systemctl", "busctl", "launcher ", "podman "])
        assert not list(home.iterdir())
    package.write_bytes(header + body[:-1])
    calls, output = run("--check", script=package, rc=1)
    assert "download is damaged" in output and "podman " not in calls
    assert not list(home.iterdir())

    # Reject malformed or unavailable images and a failing controller check
    # before changing the installation. Standalone checks need no radio.
    assert " run " not in run("--no-start", image="z", rc=1)[0]
    for fault in ("missing", "unprivileged", "check"):
        calls, _ = run("--no-start", fault=fault, rc=1)
        assert " tag " not in calls
    assert not list(home.iterdir())
    for existing in (launcher, unit, pin):
        write(existing, "unrelated\n")
        calls, _ = run("--no-start", rc=1)
        assert " build " not in calls and existing.read_text() == "unrelated\n"
        existing.unlink()

    # A restore can precede the first installation. Never guess that incomplete
    # or non-private state is a new gateway, even without an install receipt.
    state.mkdir(mode=0o700)
    (state / "native").mkdir(mode=0o700)
    marker = state / "native/fixture"
    write(marker, "restored\n")
    run("--no-start", rc=1)
    assert not otbr.exists() and not starting.exists()
    otbr.mkdir(mode=0o700)
    for directory in (state, otbr):
        directory.chmod(0o750)
        run("--no-start", rc=1)
        assert not starting.exists()
        directory.chmod(0o700)
    assert " build " not in run("--no-start", fault="python", rc=1)[0]

    # A failed first install must leave no half-installed launcher or unit.
    run("--no-start", fault="stage", rc=1)
    assert not any(f.exists() for f in managed)
    assert not list(unit.parent.glob(unit.name + ".*")), "abandoned staging file"

    # Stage an installation for restore. The incoming identity and any
    # unrelated files must survive a repeat installation and an upgrade.
    calls, _ = run("--no-start")
    assert "cleanup-stopped" not in calls and not starting.exists()
    installed("a")
    # v0.1.3 had four files. Only accept the missing helper with its old receipt.
    old = receipt.read_text().splitlines(keepends=True)[:4]
    flasher.unlink()
    assert "edited" in run("--no-start", rc=1)[1]
    write(receipt, "".join(old))
    write(flasher, "# unrelated\n")
    assert "edited" in run("--no-start", rc=1)[1]
    flasher.unlink()
    run("--no-start")
    installed("a")
    # A manual install upgrades a pre-updater receipt exactly once. If the
    # newer helper is then lost or replaced, an ordinary install must refuse.
    old = receipt.read_text().splitlines(keepends=True)[:3]
    flasher.unlink()
    updater.unlink()
    assert "edited" in run("--no-start", rc=1)[1]
    write(receipt, "".join(old))
    write(updater, "# unrelated\n")
    assert "edited" in run("--no-start", rc=1)[1]
    updater.unlink()
    run("--no-start")
    installed("a")
    inodes = [f.stat().st_ino for f in managed]
    assert "cleanup-stopped" not in run("--no-start")[0]
    assert inodes == [f.stat().st_ino for f in managed]
    launcher.chmod(0o644)
    run("--no-start")
    installed("a")
    original = snapshot(managed)
    for directory in (state, otbr):
        saved = root / "previous"
        directory.rename(saved)
        run("--no-start", image="b", rc=1)
        assert not directory.exists() and snapshot(managed) == original
        saved.rename(directory)
    write(unit, "local edit\n", 0o644)
    assert "Check passed" in run("--check")[1]
    assert "edited" in run("--no-start", image="b", rc=1)[1]
    assert unit.read_text() == "local edit\n"
    write(unit, "test unit\n", 0o644)

    # Take the actual advisory locks from the test process.
    install_lock = base / "install.lock"
    write(install_lock, "busy\n")
    for lock in (install_lock, base):
        fd = os.open(lock, os.O_RDONLY)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            calls, _ = run("--no-start", image="b", rc=1)
            assert "mv " not in calls and install_lock.read_text() == "busy\n"
        finally:
            os.close(fd)
        assert snapshot(managed) == original
    write(pkg / "deploy/matterscout", LAUNCHER + "# version two\n", 0o755)
    write(pkg / "deploy/matterscout.service", "updated unit\n")
    before = set(home.rglob("*"))
    run("--no-start", image="b", fault="move", rc=1)
    assert snapshot(managed) == original, "partial upgrade after failed replacement"
    assert set(home.rglob("*")) == before, "abandoned staging files"
    run("--no-start", image="b")
    installed("b")
    assert marker.read_text() == "restored\n" and not starting.exists()

    # Activation preflight and readiness. Only a terminal may display a code.
    run(image="b", rc=1)
    radio.symlink_to("/dev/null")
    for fault in ("other", "legacy", "uncertain", "busy"):
        calls, _ = run(image="b", fault=fault, rc=1)
        assert " enable " not in calls
    calls, output = run(image="b")
    sequence(calls, "daemon-reload:b", "start:b", "enable:b")
    assert "launcher ready" in calls and "matterscout login" in output
    assert active.exists()
    calls, output = run(image="b", tty=True)
    assert calls.count("launcher login") == 1 and "fixture-login" in output
    assert " stop " not in calls and "cleanup-stopped" not in calls
    for mode, image, fault in [(("--no-start",), "b", ""), (("--no-start",), "c", ""), ((), "c", "check")]:
        calls, _ = run(*mode, image=image, fault=fault, rc=1)
        assert " stop " not in calls and "cleanup-stopped" not in calls and active.exists()
        installed("b")

    # Verify the installed service, unit, executable and pin after each failure.
    # An old container must be cleaned against the old pin and a new one against
    # the candidate pin, before restoring the previous files and restarting.
    original = snapshot(managed)
    write(pkg / "deploy/matterscout", LAUNCHER + "# version three\n", 0o755)
    write(pkg / "deploy/matterscout.service", "version three unit\n")
    for fault in ("stop-error", "term-stop", "cleanup", "move", "hup-replace",
                  "reload", "start", "hup-start", "enable", "timeout"):
        calls, _ = run(image="c", fault=fault, rc=1)
        steps = ["stop:b"]
        if fault in ("stop-error", "term-stop"):
            assert "cleanup-stopped" not in calls and "mv " not in calls
        else:
            steps.append("cleanup:b")
        if fault in ("reload", "start", "hup-start", "enable", "timeout"):
            steps.append("daemon-reload:c")
            if fault != "reload":
                steps.append("start:c")
                if fault == "enable":
                    steps.append("enable:c")
                steps.extend(["stop:c", "cleanup:c"])
            steps.append("daemon-reload:b")
        sequence(calls, *steps, "start:b")
        assert snapshot(managed) == original and active.read_text().strip() == "b" * 64
        assert marker.read_text() == "restored\n" and not starting.exists()
    # A stopped gateway is the normal starting point after a cold backup.
    active.unlink()
    for fault in ("reload", "start", "failed", "timeout", "enable"):
        calls, output = run(image="c", fault=fault, rc=1)
        sequence(calls, "cleanup:b", "daemon-reload:c", "stop:c", "cleanup:c", "daemon-reload:b")
        assert "Restored the previous installation" in output
        assert not active.exists() and "start:b" not in calls and "stop:b" not in calls
        assert snapshot(managed) == original and marker.read_text() == "restored\n"
        if fault != "enable":
            assert " enable " not in calls
    write(active, "b" * 64 + "\n")
    calls, output = run(image="c")
    sequence(calls, "stop:b", "cleanup:b", "daemon-reload:c", "start:c", "enable:c")
    assert calls.index(" enable ") > calls.index("launcher ready")
    assert 'sudo loginctl enable-linger "$USER"' in output
    installed("c")
    calls, output = run(image="c", fault="failed", rc=1)
    assert "not ready" in output and " stop " not in calls and "cleanup-stopped" not in calls
    installed("c")
    assert marker.read_text() == "restored\n"

    # The update command preserves both activity and enablement. It must
    # neither issue a login code nor replace a changed or unverified image.
    original = snapshot(managed)
    write(pkg / "deploy/update.py", "# updated helper\n")
    request = ("--update", "c"*64, "0.2.0")
    for args, fault in [(("--update", "a"*64, "0.2.0"), ""),
                        (("--update", "c"*64, "0.2.1"), ""),
                        (request, "changing"), (request, "stopped"), (request, "check")]:
        calls, _ = run(*args, image="d", fault=fault, rc=1)
        assert " stop " not in calls and " tag " not in calls
        assert snapshot(managed) == original and active.exists()
    preference = state / "updates.json"
    write(preference, '{"enabled":true,"revision":1,"checked":1234,"result":{"requested":"0.2.0"}}')
    checked = hashlib.sha256(preference.read_bytes()).hexdigest()
    env.update(MATTERSCOUT_AUTO_INVOCATION=f'{1:032d}', MATTERSCOUT_AUTO_POLICY=checked)
    def cancelled(fault=""):
        calls, _ = run(*request, image="d", fault=fault, rc=1)
        assert " stop " not in calls and "cleanup-stopped" not in calls
        assert snapshot(managed) == original and active.exists()
    cancelled("replaced")
    env["MATTERSCOUT_AUTO_POLICY"] = "f"*64
    cancelled()
    env["MATTERSCOUT_AUTO_POLICY"] = checked
    activity = os.open(otbr, os.O_RDONLY | os.O_DIRECTORY)
    try:
        fcntl.flock(activity, fcntl.LOCK_SH)
        cancelled()
    finally:
        os.close(activity)
    calls, _ = run(*request, image="d", fault="failed", rc=1)
    sequence(calls, "stop:c", "start:d", "stop:d", "cleanup:d", "start:c")
    assert snapshot(managed) == original and active.read_text().strip() == "c"*64
    calls, _ = run(*request, image="d", tty=True)
    sequence(calls, "stop:c", "cleanup:c", "daemon-reload:d", "start:d")
    assert "launcher ready" in calls and "launcher login" not in calls and " enable " not in calls
    assert "loginctl " not in calls
    installed("d")
    active.unlink()
    radio.unlink()
    request = ("--update", "d"*64, "0.2.0")
    assert "Automatic update cancelled" in run(*request, image="e", rc=1)[1]
    del env["MATTERSCOUT_AUTO_POLICY"], env["MATTERSCOUT_AUTO_INVOCATION"]
    preference.unlink()
    run(*request, image="e", fault="reload", rc=1)
    installed("d")
    calls, output = run(*request, image="e")
    sequence(calls, "cleanup:d", "daemon-reload:e")
    assert "remains stopped" in output and not active.exists()
    assert all(action not in calls for action in (" start ", " stop ", " enable ", "busctl"))
    installed("e")
    assert marker.read_text() == "restored\n" and not starting.exists()
    radio.symlink_to("/dev/null")

    # Direct install in a new account, with no prior --no-start or user unit.
    for mode in [("--no-start",), ()]:
        fresh = root / ("staged" if mode else "direct")
        fresh.mkdir()
        env.update(HOME=str(fresh), UNIT=str(fresh / unit.relative_to(home)),
                   LAUNCHER=str(fresh / launcher.relative_to(home)))
        current = fresh / state.relative_to(home)
        if mode:
            for fault in ("partial", "arrival"):
                run(*mode, fault=fault, rc=1)
                assert not any((fresh / f.relative_to(home)).exists() for f in managed)
                assert not list(current.parent.glob(".new-state.*"))
                if fault == "arrival":
                    current.rmdir()  # The competing empty directory must survive intact.
                assert not current.exists()
        if not mode:
            calls, _ = run(*mode, fault="wizard", rc=1)
            assert (current / ".awaiting-setup").is_dir() and not (current / ".starting").exists()
            assert " start " not in calls and not active.exists()
        calls, _ = run(*mode)
        assert "cleanup-stopped" not in calls
        if not mode:
            sequence(calls, "daemon-reload:a", "start:a", "enable:a")
            assert calls.index(" enable ") > calls.index("launcher ready") and active.exists()
        assert (fresh / pin.relative_to(home)).read_text() == "a" * 64 + "\n"
        first = current / (".awaiting-setup" if mode else ".starting")
        for path in (current, current / "otbr", first):
            assert path.is_dir() and stat.S_IMODE(path.stat().st_mode) == 0o700
        assert not list(first.iterdir())
        if mode:
            first.rename(current / ".starting")  # The older staged installer.
            calls, output = run(*mode, image="b")
            assert first.is_dir() and not (current / ".starting").exists()
            assert "matterscout setup" in output and " start " not in calls
        first.rmdir()  # Simulate completed initialization.
        run(*mode)
        assert not first.exists(), "a repeat install must never authorize reinitialization"

print("Installer passed archive, image, restore, upgrade, rollback, lock and service checks.")
PY
