#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Prepare one base SMLIGHT SLZB-07. Called under both managed launcher locks."""

import hashlib
import http.client
import os
from pathlib import Path
import re
import signal
import stat
import subprocess
import sys

# Home Assistant Silicon Labs Flasher 1.0.0, universal-silabs-flasher 1.3.0.
# Pin the two platform manifests, not the mutable upstream tag.
IMAGE = "ghcr.io/home-assistant/app-silabs-flasher@sha256:"
DIGESTS = {
    "aarch64": "110bebcacaae1c9433561680bd781d3a6b2fd94c2c61997ae6889d5836983c3e",
    "x86_64": "98640f0365de82fc325268c4add51770e17acda5cf499749ea5442f8e7925313",
}
FIRMWARE = ("/darkxst/silabs-firmware-builder/d3f417f250b3f9d52fa797c3a5b2ad74d926e693/"
            "firmware_builds/slzb-07/ot-rcp-v2.4.5.0-slzb-07-460800.gbl")
VERSION = "SL-OPENTHREAD/2.4.5.0_GitHub-797150858"
SIZE = 109068
SHA256 = "95802b5d2994523e08544b3615d4930a922facc72ad33f96c74da50e1a7e9b7b"
RECOVERY = "https://smlight.tech/support/manuals/books/slzb-07pxmgx/page/device-update"
BY_ID = Path("/dev/serial/by-id")
PREFIX = "usb-SMLIGHT_SMLIGHT_SLZB-07_"
PODMAN = ["podman", "--remote=false"]

# The worker gets one serial node, no USB bus, GPIO, network or gateway mounts.
# Use EZSP's own bootloader command instead of resetting CP210x chips by label.
# Only return fixed status words. Adapter diagnostics can include identifiers.
WORKER = r"""
import asyncio
import os
import sys
from pygbl import parse_firmware_image
from universal_silabs_flasher.const import ApplicationType as App, FirmwareImageType
from universal_silabs_flasher.firmware import get_nabucasa_metadata
from universal_silabs_flasher.flasher import Flasher

PORT = "/dev/slzb07"
THREAD = [(App.SPINEL, 460800)]
ZIGBEE = [(App.EZSP, 115200), (App.EZSP, 460800)]

async def detect(methods):
    radio = Flasher(device=PORT, probe_methods=methods)
    await radio.probe_app_type()
    return radio

async def run():
    action, expected, device, inode = sys.argv[1:]
    node = os.stat(PORT)
    if (node.st_rdev, node.st_ino) != (int(device), int(inode)):
        return "changed"
    if action == "probe":
        radio = await detect(THREAD + ZIGBEE)
        if radio.app_type == App.EZSP:
            return "zigbee"
        if radio.app_type == App.SPINEL:
            return "thread"
        return "unsupported"
    if action != "convert":
        return "unsupported"
    firmware = parse_firmware_image(sys.stdin.buffer.read())
    meta = get_nabucasa_metadata(firmware)
    if (meta.fw_type != FirmwareImageType.OPENTHREAD_RCP or meta.baudrate != 460800
            or not meta.ot_rcp_version or meta.ot_rcp_version.orig_version != expected):
        return "invalid"
    radio = await detect(ZIGBEE)
    if radio.app_type != App.EZSP:
        return "changed"
    print("bootloader", flush=True)
    await radio.enter_bootloader()
    print("writing", flush=True)
    await radio.flash_firmware(firmware, run_firmware=True)
    print("verifying", flush=True)
    await asyncio.sleep(2)
    radio = await detect(THREAD)
    if (radio.app_type == App.SPINEL and radio.app_baudrate == 460800
            and radio.app_version.orig_version.split(";")[0] == expected):
        return "verified"
    return "unverified"

print(asyncio.run(run()))
"""


class FlashError(Exception):
    pass


def descriptors(port):
    usb = (Path("/sys/class/tty") / port.name / "device").resolve(strict=True).parents[1]
    return tuple((usb / key).read_text(encoding="ascii").strip()
                 for key in ("serial", "idVendor", "idProduct", "manufacturer", "product"))


def identify():
    matches = list(BY_ID.glob(PREFIX + "*"))
    if not matches:
        raise FlashError("Connect one base SMLIGHT SLZB-07. Other models are unsupported.")
    if len(matches) != 1:
        raise FlashError("Disconnect all other SLZB-07 sticks and retry.")
    link = matches[0]
    port = link.resolve(strict=True)
    if not link.is_symlink() or not re.fullmatch(r"/dev/ttyUSB[0-9]+", str(port)):
        raise FlashError("Unexpected serial device. Check the USB stick.")
    serial, vendor, product, maker, model = descriptors(port)
    if (not serial or link.name != PREFIX + serial + "-if00-port0"
            or (vendor, product, maker, model) != ("10c4", "ea60", "SMLIGHT", "SMLIGHT SLZB-07")):
        raise FlashError("USB identity does not match the base SLZB-07. Nothing written.")
    node = port.stat()
    if not stat.S_ISCHR(node.st_mode) or not os.access(port, os.R_OK | os.W_OK):
        raise FlashError("Check serial permissions and dialout group membership.")
    return port, node.st_rdev, node.st_ino, serial


def check_idle(port):
    # The launcher holds the install and startup locks. Also check for
    # an orphaned gateway, a native border router or a separate serial app.
    active = subprocess.run(["systemctl", "--user", "show", "matterscout.service",
                             "--property=ActiveState", "--value"], capture_output=True, timeout=10)
    if active.returncode or active.stdout.strip() not in (b"inactive", b"failed"):
        raise FlashError("Stop the gateway first with systemctl --user stop matterscout.service")
    info = subprocess.run(PODMAN + ["info", "--format", "{{.Host.Security.Rootless}} {{.Host.OCIRuntime.Name}}"],
                          capture_output=True, timeout=15)
    if info.returncode or info.stdout.strip() != b"true crun":
        raise FlashError("Use rootless Podman with crun.")
    ps = subprocess.run(PODMAN + ["ps", "--format", "{{.Names}}"], capture_output=True, timeout=15)
    if ps.returncode or {b"matterscout", b"matter-gw-otbr"}.intersection(ps.stdout.splitlines()):
        raise FlashError("Check Podman and stop the gateway and border router first.")
    for fd in Path("/proc").glob("[0-9]*/fd/*"):
        try:
            if os.readlink(fd) == str(port):
                raise FlashError("Serial port in use. Close the other application and retry.")
        except (FileNotFoundError, PermissionError, ProcessLookupError):
            continue


def download():
    conn = http.client.HTTPSConnection("raw.githubusercontent.com", timeout=30)
    try:
        conn.request("GET", FIRMWARE, headers={"User-Agent": "MatterScout-flash"})
        with conn.getresponse() as response:
            if response.status != 200:
                raise FlashError("Could not download SLZB-07 firmware. Nothing written.")
            data = response.read(SIZE + 1)
    finally:
        conn.close()
    if len(data) != SIZE or hashlib.sha256(data).hexdigest() != SHA256:
        raise FlashError("Firmware size or SHA-256 mismatch. Nothing written.")
    return data


def flasher_image():
    digest = DIGESTS.get(os.uname().machine)
    if not digest:
        raise FlashError("Use 64-bit x86 or ARM Linux.")
    image = IMAGE + digest
    if subprocess.run(PODMAN + ["image", "exists", image], capture_output=True, timeout=15).returncode:
        print("Downloading the pinned Silicon Labs flasher…", flush=True)
        if subprocess.run(PODMAN + ["pull", "--quiet", image], capture_output=True, timeout=420).returncode:
            raise FlashError("Cannot download the flasher from ghcr.io. Nothing written.")
    return image


def worker(image, identity, data=None):
    port, device, inode, _ = identity
    check_idle(port)
    if identify() != identity:
        raise FlashError("The USB stick changed. Start again.")
    action = "probe" if data is None else "convert"
    cmd = PODMAN + ["run", "--rm", "--interactive", "--pull=never", "--network=none",
                    "--read-only", "--http-proxy=false", "--cap-drop=all", "--log-driver=none",
                    "--sig-proxy=false",
                    "--security-opt=no-new-privileges", "--group-add", "keep-groups",
                    "--device", f"{port}:/dev/slzb07", "--entrypoint", "/usr/local/bin/python3",
                    image, "-I", "-B", "-c", WORKER, action, VERSION, str(device), str(inode)]
    # The programmer owns transfer timeouts. Never kill a firmware write on
    # a wall-clock deadline, especially on slower single-board computers.
    if data is None:
        result = subprocess.run(cmd, input=b"", capture_output=True, timeout=90)
    else:
        # Keep the host locks until Podman exits even if an SSH session drops.
        previous = {sig: signal.signal(sig, signal.SIG_IGN)
                    for sig in (signal.SIGHUP, signal.SIGINT, signal.SIGQUIT)}
        try:
            result = subprocess.run(cmd, input=data, capture_output=True, start_new_session=True)
        finally:
            for sig, handler in previous.items():
                signal.signal(sig, handler)
    lines = result.stdout.splitlines()
    if not result.returncode and lines == [b"changed"]:
        raise FlashError("The USB stick changed. Start again.")
    if data is None:
        if not result.returncode and lines in ([b"zigbee"], [b"thread"]):
            return lines[0].decode("ascii")
        raise FlashError(f"Could not identify supported firmware. Nothing written. See {RECOVERY}")
    if not result.returncode and lines == [b"bootloader", b"writing", b"verifying", b"verified"]:
        return
    if b"verifying" in lines:
        raise FlashError("Upload finished but Thread verification failed. Reconnect the stick and run matterscout flash --check.")
    if b"writing" in lines or b"bootloader" in lines:
        raise FlashError(f"Could not complete flashing. Keep the gateway stopped. See {RECOVERY}")
    raise FlashError("Could not confirm firmware and stick identity. No successful flash reported.")


def main(args):
    if args not in ([], ["--check"]) or os.geteuid() == 0:
        raise FlashError("Run matterscout flash [--check] as the gateway user.")
    if not args and not sys.stdin.isatty():
        raise FlashError("Flashing needs an interactive terminal. Use --check to inspect only.")
    identity = identify()
    check_idle(identity[0])
    image = flasher_image()
    print(f"Checking the base SMLIGHT SLZB-07 on {identity[0]}…", flush=True)
    if worker(image, identity) == "thread":
        print("Thread radio already responding at 460800 baud. No firmware changed.")
        return
    print("Detected Zigbee coordinator firmware.")
    if args:
        print("Run matterscout flash to convert this stick to OpenThread RCP.")
        return
    print("This replaces Zigbee with OpenThread RCP 2.4.5.0. Zigbee devices will lose this coordinator.")
    print("Moving an existing gateway? Use its original radio. A new stick has a different identity.")
    if input("Type FLASH to replace the firmware: ") != "FLASH":
        raise FlashError("Cancelled. Nothing written.")
    print("Downloading and verifying firmware…", flush=True)
    data = download()
    print("Keep the stick connected and the computer powered on until verification finishes.", flush=True)
    worker(image, identity, data)
    print("Verified OpenThread RCP 2.4.5.0 at 460800 baud. The gateway is still stopped.")


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except FlashError as exc:
        sys.exit(f"MatterScout: {exc}")
    except (KeyboardInterrupt, EOFError):
        sys.exit("MatterScout: Interrupted. Check the stick with matterscout flash --check before startup.")
    except (OSError, UnicodeError, http.client.HTTPException, subprocess.SubprocessError):
        sys.exit("MatterScout: Check the USB connection, permissions, Podman and network. Flash not verified.")
