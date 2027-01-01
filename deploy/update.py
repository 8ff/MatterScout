# SPDX-License-Identifier: GPL-3.0-or-later
"""Host-side update for an installed MatterScout gateway. Python 3.9+, no tokens."""

from contextlib import closing
import fcntl
import hashlib
import http.client
import io
import json
import os
from pathlib import Path
import re
import shutil
import socket
import ssl
import stat
import struct
import time
import subprocess
import sys
import tempfile
from urllib.parse import urlsplit


REPO = "8ff/MatterScout"
LATEST = f"https://api.github.com/repos/{REPO}/releases/latest"
RELEASES = f"https://github.com/{REPO}/releases"
COMPONENT = r"(?:0|[1-9][0-9]{0,8})"


class UpdateError(Exception):
    pass


def architecture():
    host = os.uname()
    arch = {"x86_64": "amd64", "aarch64": "arm64"}.get(host.machine)
    if host.sysname != "Linux" or sys.maxsize <= 2**32 or not arch:
        raise UpdateError("Updates require 64-bit Linux on x86-64 or ARM64.")
    return arch


def version(text):
    if not isinstance(text, str) or not re.fullmatch(rf"{COMPONENT}\.{COMPONENT}\.{COMPONENT}", text):
        raise UpdateError("Expected a stable release version such as 1.2.3.")
    return tuple(map(int, text.split(".")))


def fetch(url, limit, output):
    """Only follow the GitHub download redirect. Never print signed CDN URLs."""
    headers = {"User-Agent": "MatterScout-updater", "Accept": "application/octet-stream"}
    if url == LATEST:
        headers.update({"Accept": "application/vnd.github+json", "X-GitHub-Api-Version": "2026-03-10"})
    for hop in range(2):
        target = urlsplit(url)
        hosts = {"release-assets.githubusercontent.com"} if hop else {"api.github.com", "github.com"}
        if target.scheme != "https" or target.netloc not in hosts:
            raise UpdateError("Unexpected GitHub download address.")
        path = target.path + ("?" + target.query if target.query else "")
        with closing(http.client.HTTPSConnection(target.netloc, timeout=20)) as connection:
            connection.request("GET", path, headers=headers)
            with connection.getresponse() as response:
                if response.status == 302 and target.netloc == "github.com":
                    url = response.getheader("Location", "")
                    continue
                if response.status == 404 and url == LATEST:
                    raise UpdateError(f"No public stable release is available yet. Check {RELEASES}.")
                if response.status in (403, 429):
                    raise UpdateError("GitHub refused the request or reached its rate limit. Try again later.")
                if response.status != 200:
                    raise UpdateError(f"GitHub download failed (HTTP {response.status}).")
                digest = hashlib.sha256()
                remaining = limit
                while block := response.read(min(65536, remaining + 1)):
                    remaining -= len(block)
                    if remaining < 0:
                        raise UpdateError("GitHub response exceeded the expected size.")
                    digest.update(block)
                    output.write(block)
                return limit - remaining, "sha256:" + digest.hexdigest()
    raise UpdateError("Unexpected GitHub redirect.")


def asset(release, name, limit):
    items = release.get("assets")
    if not isinstance(items, list) or not all(isinstance(a, dict) for a in items):
        raise UpdateError("Missing release assets.")
    matches = [item for item in items if item.get("name") == name]
    if len(matches) != 1:
        raise UpdateError(f"Expected exactly one {name} in the release.")
    item = matches[0]
    url = f"{RELEASES}/download/{release['tag_name']}/{name}"
    size, digest = item.get("size"), item.get("digest")
    if (item.get("state") != "uploaded" or item.get("browser_download_url") != url
            or type(size) is not int or not 0 < size <= limit
            or not isinstance(digest, str) or not re.fullmatch("sha256:[a-f0-9]{64}", digest)):
        raise UpdateError(f"Invalid GitHub metadata for {name}.")
    return url, size, digest


def download(metadata, output):
    url, size, digest = metadata
    if fetch(url, size, output) != (size, digest):
        raise UpdateError("The download does not match GitHub's size and SHA-256 digest.")


def lookup(installed):
    arch = architecture()
    data = io.BytesIO()
    fetch(LATEST, 2 * 1024 * 1024, data)
    release = json.loads(data.getvalue())
    if (not isinstance(release, dict) or release.get("draft") is not False
            or release.get("prerelease") is not False or not isinstance(release.get("tag_name"), str)
            or not release["tag_name"].startswith("v")):
        raise UpdateError("GitHub did not return a published stable release.")
    latest = release["tag_name"][1:]
    candidate = version(latest)
    if candidate <= installed:
        return latest, None, None
    name = f"matterscout-{latest}-linux-{arch}.run"
    return latest, asset(release, name, 128 * 1024 * 1024), asset(release, "SHA256SUMS", 64 * 1024)


def update(current, image, check):
    installed = version(current)
    print(f"MatterScout {current} installed. Checking {REPO} for updates…", flush=True)
    latest, installer, checksums = lookup(installed)
    if "MATTERSCOUT_EXPECTED_RELEASE" in os.environ:
        if (not installer or latest != os.environ["MATTERSCOUT_EXPECTED_RELEASE"]
                or installer[2] != os.environ.get("MATTERSCOUT_EXPECTED_DIGEST")):
            raise UpdateError("The release changed. Check again before installing.")
    if not installer:
        if latest == current:
            print("Already up to date.")
        else:
            print(f"Installed version is newer than {latest}. Keeping {current}.")
        return
    name = installer[0].rsplit("/", 1)[1]
    print(f"MatterScout {latest} available. {RELEASES}/tag/v{latest}", flush=True)
    if check:
        print("Back up your gateway, then run matterscout update to install.")
        return

    manifest = io.BytesIO()
    download(checksums, manifest)
    lines = manifest.getvalue().decode("ascii").splitlines()
    matching = [line for line in lines if line.endswith(name)]
    expected = installer[2].removeprefix("sha256:")
    if matching != [f"{expected}  {name}"]:
        raise UpdateError("SHA256SUMS does not match the release installer.")

    with tempfile.TemporaryDirectory(prefix="matterscout-update-") as directory:
        path = Path(directory) / name
        print("Downloading and verifying the Linux installer…", flush=True)
        with path.open("xb") as output:
            download(installer, output)
        # Keep stdin closed. An update must never prompt for sudo or issue a login code.
        result = subprocess.run(["bash", path, "--update", image, latest], stdin=subprocess.DEVNULL)
        if result.returncode:
            raise UpdateError("Installation failed. Check the installer output above.")
    print(f"Updated MatterScout from {current} to {latest}.")


# The dashboard has no Podman socket, user bus or installer mount. This
# listener accepts a small closed set of operations on one Unix socket
# created for this service invocation. No caller-supplied URLs or commands.
UNIT = "matterscout.service"
JOB = "matterscout-maintenance.service"


def automatic_policy(latest, expected, invocation):
    # The job outlives the service which requested it. Only an owner-approved
    # attempt for this exact release and this invocation can restart it.
    if not (re.fullmatch("[0-9a-f]{64}", expected) and re.fullmatch("[0-9a-f]{32}", invocation)):
        raise UpdateError("Invalid automatic update request.")
    path = Path.home() / ".local/share/matterscout/state/updates.json"
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as source:
        info = os.fstat(source.fileno())
        if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid()
                or info.st_nlink != 1 or info.st_mode & 0o077):
            raise UpdateError("Invalid automatic update settings.")
        data = source.read(1025)
    if len(data) > 1024 or hashlib.sha256(data).hexdigest() != expected:
        raise UpdateError("Automatic update settings changed.")
    policy = json.loads(data)
    if (not isinstance(policy, dict) or policy.get("enabled") is not True
            or policy.get("result") != {"requested": latest}):
        raise UpdateError("Automatic update cancelled.")


def submit(task, image, offer=None):
    # Run outside the controller unit so stopping the old gateway cannot
    # cancel the installer halfway through its rollback protection.
    args = ["systemd-run", "--user", "--quiet", "--collect", "--unit=" + JOB,
            "--property=Type=exec", "--property=RuntimeMaxSec=1800", "--",
            sys.executable, "-I", str(Path(__file__).resolve()), "--perform", task, image]
    if offer:
        args += list(offer)
    submitted = subprocess.run(args, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                               stderr=subprocess.DEVNULL, timeout=12)
    return "accepted" if submitted.returncode == 0 else "unavailable"


def perform(task, image, *offer):
    if not re.fullmatch("[0-9a-f]{64}", image):
        raise UpdateError("Invalid image ID.")
    # Give the browser a chance to receive the response before a requested stop.
    time.sleep(2)
    base = Path.home() / ".local/share/matterscout"

    def verify_pin():
        if (base / "image-id").read_text().strip().removeprefix("sha256:") != image:
            raise UpdateError("The installation has changed. Check its status.")

    if task in ("stop", "apply-listen") and not offer:
        # Serialize with a manual upgrade. Otherwise an installer could restart
        # this controller after it has been stopped to move its identity.
        flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
        with os.fdopen(os.open(base / "install.lock", flags), "rb") as lock:
            info = os.fstat(lock.fileno())
            if not stat.S_ISREG(info.st_mode) or info.st_uid != os.geteuid():
                raise UpdateError("Invalid installation lock.")
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                raise UpdateError("Installation in progress. Check its status before moving.") from None
            verify_pin()
            if task == "apply-listen":
                # Always respect a concurrent manual stop or completed migration.
                subprocess.run(["systemctl", "--user", "try-restart", UNIT], check=True, timeout=180)
                return
            subprocess.run(["systemctl", "--user", "disable", UNIT], check=True, timeout=60)
            subprocess.run(["systemctl", "--user", "stop", UNIT], check=True, timeout=120)
    elif (task == "install" and len(offer) == 2) or (task == "automatic" and len(offer) == 4):
        verify_pin()
        latest, digest = offer[:2]
        version(latest)
        if not re.fullmatch("sha256:[0-9a-f]{64}", digest):
            raise UpdateError("Missing installer digest.")
        env = dict(os.environ, MATTERSCOUT_EXPECTED_RELEASE=latest, MATTERSCOUT_EXPECTED_DIGEST=digest)
        if task == "automatic":
            policy, invocation = offer[2:]
            automatic_policy(latest, policy, invocation)
            env.update(MATTERSCOUT_AUTO_POLICY=policy, MATTERSCOUT_AUTO_INVOCATION=invocation)
        # The public launcher checks its installation receipt once more.
        subprocess.run([Path.home() / ".local/bin/matterscout", "update"],
                       env=env, stdin=subprocess.DEVNULL, check=True)
    else:
        raise UpdateError("Unknown maintenance operation.")


PROXY = "/usr/lib/systemd/systemd-socket-proxyd"
ADDRESSES = {"all": "0.0.0.0", "local": "127.0.0.1"}


def port_helper():
    # Never request sudo from a browser or weaken host-wide port permissions.
    if int(Path("/proc/sys/net/ipv4/ip_unprivileged_port_start").read_text()) <= 80:
        return []
    if not shutil.which("authbind"):
        raise PermissionError()
    return ["authbind"]


def test_port(mode, port):
    if mode not in ADDRESSES or (port != 80 and (not 1024 <= port <= 65535 or port == 8081)):
        return "unavailable"
    address = ADDRESSES[mode]
    try:
        with socket.socket() as probe:
            probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            if port != 80:
                probe.bind((address, port))
                probe.listen()
                return "available"
            if not shutil.which("systemd-socket-activate") or not os.access(PROXY, os.X_OK):
                return "unavailable"
            probe.bind(("127.0.0.1", 5581))
            probe.listen()
            check = subprocess.run([*port_helper(), sys.executable, "-I", "-c",
                                    "import socket,sys;s=socket.socket();s.bind((sys.argv[1],80));s.listen()",
                                    address], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                   stderr=subprocess.DEVNULL, timeout=5)
            return "available" if check.returncode == 0 else "permission"
    except PermissionError:
        return "permission"
    except (OSError, ValueError, subprocess.SubprocessError):
        return "unavailable"


def serve_port_80(mode):
    try:
        helper = port_helper()
        if not shutil.which("systemd-socket-activate") or not os.access(PROXY, os.X_OK):
            raise PermissionError()
    except (PermissionError, ValueError):
        sys.exit("Port 80 needs host permission and systemd socket tools. Use http://127.0.0.1:5580/ locally.")
    # Wait for the isolated browser-only handler before opening the public socket.
    for _ in range(120):
        with closing(http.client.HTTPConnection("127.0.0.1", 5581, timeout=2)) as conn:
            try:
                conn.request("GET", "/", headers={"Host": "127.0.0.1"})
                with conn.getresponse() as response:
                    if response.status == 200 and b'id="login-code"' in response.read(262144):
                        command = [*helper, "systemd-socket-activate", "--listen=" + ADDRESSES[mode] + ":80",
                                   PROXY, "127.0.0.1:5581"]
                        os.execvp(command[0], command)
            except (OSError, http.client.HTTPException):
                pass
        time.sleep(1)
    sys.exit("Dashboard unavailable on port 80. Check the gateway service.")


class Control:
    def __init__(self, current, image):
        self.current = version(current)
        self.image = image
        self.offers = {}

    def request(self, line):
        if line in ("check", "auto-check"):
            # An unattended check cannot change a release under review.
            key = "install" if line == "check" else "auto-install"
            self.offers.pop(key, None)
            latest, installer, _ = lookup(self.current)
            if version(latest) <= self.current:
                return "current"
            self.offers[key] = (latest, installer[2], time.monotonic() + 600)
            return "available " + latest
        if line in ("stop", "apply-listen"):
            return submit(line, self.image)
        parts = line.split(" ")
        key = parts[0]
        if key == "test-port" and len(parts) == 3 and re.fullmatch("[1-9][0-9]{1,4}", parts[2]):
            return test_port(parts[1], int(parts[2]))
        offer = self.offers.get(key)
        if offer and len(parts) >= 2 and parts[1] == offer[0] and time.monotonic() < offer[2]:
            if key == "install" and len(parts) == 2:
                del self.offers[key]
                return submit("install", self.image, offer[:2])
            if key == "auto-install" and len(parts) == 3:
                invocation = os.environ.get("INVOCATION_ID", "")
                automatic_policy(offer[0], parts[2], invocation)
                del self.offers[key]
                return submit("automatic", self.image, (*offer[:2], parts[2], invocation))
        return "stale"

    def respond(self, conn):
        conn.settimeout(3)
        # Only processes running as the owner on the host, including the
        # unprivileged image's mapped UID 0, may use the private socket.
        _, uid, _ = struct.unpack("3i", conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
        if uid != os.geteuid():
            return
        with conn.makefile("rb") as reader:
            raw = reader.readline(128)
        if not raw.endswith(b"\n"):
            return
        try:
            result = self.request(raw[:-1].decode("ascii"))
        except (OSError, ValueError, RecursionError, UpdateError, http.client.HTTPException,
                subprocess.SubprocessError):
            result = "unavailable"
        conn.sendall((result + "\n").encode("ascii"))

    def serve(self, path):
        os.umask(0o077)
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as server:
            server.bind(str(path))
            os.chmod(path, 0o600)
            server.listen(2)
            while True:
                with server.accept()[0] as conn:
                    try:
                        self.respond(conn)
                    except OSError:
                        pass


def main():
    args = sys.argv[1:]
    if len(args) == 3 and args[0] == "--test-port" and re.fullmatch("[1-9][0-9]{1,4}", args[2]):
        sys.exit(0 if test_port(args[1], int(args[2])) == "available" else 1)
    elif len(args) == 2 and args[0] == "--port-80" and args[1] in ADDRESSES:
        serve_port_80(args[1])
    elif args[:1] == ["--perform"] and len(args) in (3, 5, 7):
        perform(*args[1:])
    elif (len(args) == 4 and args[0] == "--control"
          and re.fullmatch("[0-9a-f]{64}", args[2])):
        Control(args[1], args[2]).serve(args[3])
    elif (len(args) in (2, 3) and args[2:] in ([], ["--check"])
          and re.fullmatch("[0-9a-f]{64}", args[1])):
        update(args[0], args[1], args[2:] == ["--check"])
    else:
        sys.exit("Use matterscout update [--check].")


if __name__ == "__main__":
    try:
        main()
    except subprocess.SubprocessError:
        sys.exit("MatterScout: the maintenance request failed. Check the user service status.")
    except UpdateError as error:
        sys.exit(f"MatterScout: {error}")
    except ssl.SSLError:
        sys.exit("MatterScout: could not verify the TLS connection to GitHub. Update cancelled.")
    except (ValueError, RecursionError, http.client.HTTPException):
        sys.exit("MatterScout: invalid or incomplete GitHub response. Update cancelled.")
    except OSError:
        sys.exit("MatterScout: update failed. Check the network, TLS certificates and temporary disk space.")
    except KeyboardInterrupt:
        sys.exit("MatterScout: interrupted. Check the service status before retrying.")
