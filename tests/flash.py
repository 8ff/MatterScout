#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""No hardware, user state, network, or installed flasher required."""
from contextlib import redirect_stdout
import hashlib
import importlib.util
import io
import os
from pathlib import Path
import stat
import subprocess
import sys
from types import SimpleNamespace
import unittest
from unittest.mock import AsyncMock, Mock, patch

spec = importlib.util.spec_from_file_location("flash", Path(__file__).resolve().parents[1] / "deploy/flash.py")
flash = importlib.util.module_from_spec(spec)
with patch.object(sys, "dont_write_bytecode", True):
    spec.loader.exec_module(flash)
PORT = Path("/dev/ttyUSB42")
RADIO = (PORT, 7, 123, "sample")
IMAGE = flash.IMAGE + flash.DIGESTS["x86_64"]


class Host(unittest.TestCase):
    def test_usb_identity(self):
        link = Mock(name="link")
        link.name = flash.PREFIX + "sample-if00-port0"
        link.resolve.return_value = PORT
        link.is_symlink.return_value = True
        ids = ("sample", "10c4", "ea60", "SMLIGHT", "SMLIGHT SLZB-07")
        dev = SimpleNamespace(st_mode=stat.S_IFCHR, st_rdev=7, st_ino=123)
        with (patch.object(flash, "BY_ID") as by_id, patch.object(flash, "descriptors") as desc,
              patch.object(Path, "stat", return_value=dev), patch.object(os, "access", return_value=True) as access):
            for matches in ([], [link, link]):
                by_id.glob.return_value = matches
                with self.assertRaises(flash.FlashError):
                    flash.identify()
            by_id.glob.return_value = [link]
            for index, bad in enumerate(["different", "ffff", "xxxx", "other", "SMLIGHT SLZB-07Mg24"]):
                desc.return_value = ids[:index] + (bad,) + ids[index+1:]
                with self.assertRaises(flash.FlashError):
                    flash.identify()
            desc.return_value = ids
            self.assertEqual(flash.identify(), RADIO)
            access.return_value = False
            with self.assertRaises(flash.FlashError):
                flash.identify()
            link.resolve.return_value = Path("/dev/ttyS0")
            with self.assertRaises(flash.FlashError):
                flash.identify()

    def test_busy(self):
        def result(out):
            return subprocess.CompletedProcess([], 0, out)
        with patch.object(subprocess, "run") as run:
            for replies in [(b"active",), (b"inactive", b"false crun"),
                            (b"inactive", b"true crun", b"matter-gw-otbr\n"),
                            (b"inactive", b"true crun", b"matterscout\n")]:
                run.side_effect = list(map(result, replies))
                with self.assertRaises(flash.FlashError):
                    flash.check_idle(PORT)
            run.side_effect = list(map(result, (b"inactive", b"true crun", b"")))
            with patch.object(Path, "glob", return_value=["stub"]), patch.object(os, "readlink", return_value=str(PORT)):
                with self.assertRaisesRegex(flash.FlashError, "in use"):
                    flash.check_idle(PORT)

    def test_image_integrity(self):
        with (patch.object(flash.http.client, "HTTPSConnection") as conn,
              patch.object(flash, "SIZE", 4), patch.object(flash, "SHA256", hashlib.sha256(b"good").hexdigest())):
            reply = conn.return_value.getresponse.return_value.__enter__.return_value
            for code, body in [(302, b"good"), (404, b""), (200, b"evil"), (200, b"goo"), (200, b"good!")]:
                reply.status, reply.read.return_value = code, body
                with self.assertRaises(flash.FlashError):
                    flash.download()
            reply.status, reply.read.return_value = 200, b"good"
            self.assertEqual(flash.download(), b"good")
            reply.read.assert_called_with(5)

    def test_confirmation_and_skip(self):
        with (patch.object(flash, "identify", return_value=RADIO), patch.object(flash, "check_idle"),
              patch.object(flash, "flasher_image", return_value=IMAGE), patch.object(flash, "download") as download,
              patch.object(flash, "worker") as worker, patch.object(sys.stdin, "isatty") as tty,
              patch("builtins.input") as answer, redirect_stdout(io.StringIO())):
            tty.return_value = False
            for args in ([], ["--yes"], ["--check", "extra"]):
                with self.assertRaises(flash.FlashError):
                    flash.main(args)
            worker.assert_not_called()
            worker.return_value = "zigbee"
            flash.main(["--check"])
            tty.return_value = True
            worker.return_value = "thread"
            flash.main([])
            answer.assert_not_called()
            worker.return_value = "zigbee"
            for answer.return_value in ("", "yes", "flash"):
                with self.assertRaisesRegex(flash.FlashError, "Cancelled"):
                    flash.main([])
            download.assert_not_called()
            answer.return_value = "FLASH"
            download.return_value = b"checked"
            flash.main([])
            worker.assert_called_with(IMAGE, RADIO, b"checked")
            self.assertEqual(sum(len(c.args) == 3 for c in worker.call_args_list), 1)

    def test_hotplug_and_isolation(self):
        with (patch.object(flash, "check_idle"), patch.object(flash, "identify") as identity,
              patch.object(subprocess, "run") as run):
            identity.return_value = (PORT, 7, 124, "sample")
            with self.assertRaisesRegex(flash.FlashError, "changed"):
                flash.worker(IMAGE, RADIO, b"test")
            run.assert_not_called()
            identity.return_value = RADIO
            for out in (b"", b"verified\n", b"bootloader\n", b"bootloader\nwriting\nverifying\nunverified\n"):
                run.return_value = subprocess.CompletedProcess([], 0, out)
                with self.assertRaises(flash.FlashError):
                    flash.worker(IMAGE, RADIO, b"test")
            run.return_value = subprocess.CompletedProcess([], 0, b"bootloader\nwriting\nverifying\nverified\n")
            flash.worker(IMAGE, RADIO, b"test")
            args = run.call_args.args[0]
            for option in ("--network=none", "--read-only", "--cap-drop=all", "--pull=never",
                           "--security-opt=no-new-privileges", "--log-driver=none", IMAGE):
                self.assertIn(option, args)
            self.assertEqual(args.count("--device"), 1)
            self.assertIn(str(PORT) + ":/dev/slzb07", args)
            self.assertFalse({"--volume", "--mount", "--privileged"} & set(args))
            self.assertEqual(run.call_args.kwargs["input"], b"test")


class Worker(unittest.TestCase):
    """Exercise the same Python program sent to the isolated flasher."""

    def simulate(self, action, kinds, *, baud=460800, version=flash.VERSION, inode=123):
        calls = []
        app = SimpleNamespace(SPINEL="spinel", EZSP="ezsp")
        meta = SimpleNamespace(fw_type="rcp", baudrate=baud,
                               ot_rcp_version=SimpleNamespace(orig_version=flash.VERSION))

        class Radio:
            def __init__(self, device, probe_methods):
                self.app_type = kinds.pop(0)
                self.app_version = SimpleNamespace(orig_version=version + "; EFR32")
                self.app_baudrate = 460800

            async def probe_app_type(self):
                calls.append("probe")

            async def enter_bootloader(self):
                calls.append("enter")

            async def flash_firmware(self, firmware, run_firmware):
                assert firmware == b"fixture" and run_firmware
                calls.append("write")

        modules = {
            "pygbl": SimpleNamespace(parse_firmware_image=lambda data: data),
            "universal_silabs_flasher.const": SimpleNamespace(ApplicationType=app,
                FirmwareImageType=SimpleNamespace(OPENTHREAD_RCP="rcp")),
            "universal_silabs_flasher.firmware": SimpleNamespace(get_nabucasa_metadata=lambda image: meta),
            "universal_silabs_flasher.flasher": SimpleNamespace(Flasher=Radio),
        }
        output = io.StringIO()
        with (patch.dict(sys.modules, modules), patch.object(sys, "argv", ["-c", action, flash.VERSION, "7", "123"]),
              patch.object(sys, "stdin", SimpleNamespace(buffer=io.BytesIO(b"fixture"))),
              patch("asyncio.sleep", new=AsyncMock()), redirect_stdout(output),
              patch.object(os, "stat", return_value=SimpleNamespace(st_rdev=7, st_ino=inode))):
            exec(flash.WORKER, {})
        return output.getvalue().splitlines()[-1], calls

    def test_worker_guards(self):
        self.assertEqual(self.simulate("probe", ["ezsp"]), ("zigbee", ["probe"]))
        self.assertEqual(self.simulate("probe", ["spinel"]), ("thread", ["probe"]))
        self.assertEqual(self.simulate("convert", [], inode=124), ("changed", []))
        self.assertEqual(self.simulate("convert", [], baud=115200), ("invalid", []))
        self.assertEqual(self.simulate("convert", ["spinel"]), ("changed", ["probe"]))
        sequence = ["probe", "enter", "write", "probe"]
        self.assertEqual(self.simulate("convert", ["ezsp", "spinel"]), ("verified", sequence))
        self.assertEqual(self.simulate("convert", ["ezsp", "spinel"], version="other"), ("unverified", sequence))


if __name__ == "__main__":
    unittest.main()
