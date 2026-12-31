# SPDX-License-Identifier: GPL-3.0-or-later
"""Host-side update for an installed MatterScout gateway. Python 3.9+, no tokens."""

from contextlib import closing
import hashlib
import http.client
import io
import json
import os
from pathlib import Path
import re
import ssl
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


def update(current, image, check):
    installed = version(current)
    arch = architecture()
    print(f"MatterScout {current} installed. Checking {REPO} for updates…", flush=True)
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
        if candidate == installed:
            print("Already up to date.")
        else:
            print(f"Installed version is newer than {latest}. Keeping {current}.")
        return

    name = f"matterscout-{latest}-linux-{arch}.run"
    installer = asset(release, name, 128 * 1024 * 1024)
    checksums = asset(release, "SHA256SUMS", 64 * 1024)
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


if __name__ == "__main__":
    if (len(sys.argv) not in (3, 4) or sys.argv[3:] not in ([], ["--check"])
            or not re.fullmatch("[a-f0-9]{64}", sys.argv[2])):
        sys.exit("Use matterscout update [--check].")
    try:
        update(sys.argv[1], sys.argv[2], sys.argv[3:] == ["--check"])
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
