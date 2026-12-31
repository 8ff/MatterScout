#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Run the real pipe-to-sh install and self-update against a local release fixture."""

import hashlib
import io
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tarfile
import tempfile

SCRIPT = Path(__file__).resolve().parents[1] / "get.sh"
CURL = r'''#!/usr/bin/python3 -I
import os, pathlib, shutil, sys
root = pathlib.Path(os.environ["DATA"])
args = sys.argv[1:]
assert args[0] == "-qfsSL" and args[1:5] == ["--proto", "=https", "--proto-redir", "=https"]
assert "--max-filesize" in args and args[-3] == "-o"
name, url = args[-2:]
base = "https://github.com/8ff/MatterScout/releases/"
expected = ("latest/download/SHA256SUMS" if name == "SHA256SUMS"
            else "download/v" + os.environ["VERSION"] + "/" + name)
assert url == base + expected, url
with open(root / "requests", "a") as log:
    print(name, file=log)
shutil.copyfile(root / name, name)
'''


def executable(path, body):
    path.write_text(body)
    path.chmod(0o755)


def make_asset(directory, version, arch, gateway=False, incorrect=False, failed=False):
    stem = f"matterscout-{version}-linux-{arch}"
    asset = directory / (stem + (".run" if gateway else ".tar.gz"))
    if gateway:
        executable(asset, '#!/bin/bash\n[[ $# == 0 || $* == --no-start ]] && echo "gateway fixture $*"\n')
    else:
        reported = "0.0.0" if incorrect else version
        with tarfile.open(asset, "w:gz") as archive:
            for name, content, mode in [
                ("matter-gw", f'#!/bin/sh\ntest "$1" = --version || exit 1\necho "matter-gw {reported}"\nexit {int(failed)}\n', 0o755),
                ("notices/COPYING", "Fictional license notice", 0o644),
            ]:
                info = tarfile.TarInfo(stem + "/" + name)
                info.mode = mode
                info.size = len(content)
                archive.addfile(info, io.BytesIO(content.encode()))
    return hashlib.sha256(asset.read_bytes()).hexdigest() + "  " + asset.name + "\n"


def main():
    with tempfile.TemporaryDirectory(prefix="ms-get-") as directory:
        root = Path(directory)
        home = root / "new account"
        tmp = root / "temp files"
        for d in (home, tmp):
            d.mkdir()
        executable(root / "curl", CURL)
        executable(root / "uname", '#!/bin/sh\necho "Linux $MACHINE"\n')
        env = dict(HOME=str(home), TMPDIR=str(tmp), DATA=directory, PATH=directory + ":/usr/bin:/bin",
                   VERSION="1.2.9", MACHINE="x86_64")
        manifest = root / "SHA256SUMS"
        requests = root / "requests"
        link = home / ".local/bin/matter-gw"
        launcher = link.with_name("matterscout")
        base = home / ".local/share/matterscout-native"

        def run(*args, ok=True, native=False):
            requests.write_text("")
            command = [link, "update", *args] if native else ["/bin/sh", "-s", "--", *args]
            proc = subprocess.run(command, input=b"" if native else SCRIPT.read_bytes(),
                                  cwd=root, env=env, capture_output=True, timeout=15,
                                  start_new_session=True)
            assert (proc.returncode == 0) == ok, (args, proc.returncode, proc.stdout, proc.stderr)
            assert not list(tmp.iterdir()) and not list(base.glob(".download.*"))
            return proc.stdout.decode(), requests.read_text().splitlines()

        assert not run("--help")[1] and not run("--unknown", ok=False)[1]
        assert not run("--gateway", "--binary", ok=False)[1]
        assert not run("--binary", "--no-start", ok=False)[1]
        executable(root / "id", "#!/bin/sh\necho 0\n")
        assert not run("--binary", ok=False)[1]
        assert not run("--gateway", ok=False)[1]
        assert not run("--check-from", "0.1.2", ok=False)[1]
        env["MATTER_GW_ENTERED"] = "123"
        assert not run("--binary", ok=False)[1]
        assert not run("--gateway", ok=False)[1]
        del env["MATTER_GW_ENTERED"]
        (root / "id").unlink()
        manifest.write_text(make_asset(root, "0.1.1", "amd64", gateway=True))
        assert len(run("--gateway", ok=False)[1]) == 1
        for invalid in ("0.1.0", "1.00.0", "1.0.1234567890"):
            manifest.write_text(make_asset(root, invalid, "amd64"))
            assert run(ok=False)[1] == ["SHA256SUMS"]
        env["MACHINE"] = "armv7l"
        assert not run(ok=False)[1] and not list(home.iterdir())
        env["MACHINE"] = "x86_64"
        for arch, machine in [("amd64", "x86_64"), ("arm64", "aarch64")]:
            env["MACHINE"] = machine
            lines = [make_asset(root, env["VERSION"], cpu, pkg)
                     for cpu in ("amd64", "arm64") for pkg in (False, True)]
            good = "".join(lines)
            manifest.write_text(good)
            out, log = run("--gateway")
            assert "gateway fixture" in out and log[-1].endswith(f"-linux-{arch}.run")
            assert "gateway fixture --no-start" in run("--gateway", "--no-start")[0]
            assert not link.exists() and not launcher.exists()
            for bad in ("", good * 2, "invalid\n", good.replace("1.2.9", "../bad")):
                manifest.write_text(bad)
                assert run(ok=False)[1] == ["SHA256SUMS"] and not link.exists()
            manifest.write_text("".join("0" * 64 + line[64:] for line in lines))
            run(ok=False)
            assert not link.exists()
            manifest.write_text(good)
            link.parent.mkdir(exist_ok=True, parents=True)
            link.write_text("unrelated")
            assert not run(ok=False)[1] and link.read_text() == "unrelated"
            link.unlink()
            link.symlink_to(root / "missing")
            assert not run(ok=False)[1] and link.is_symlink()
            link.unlink()
            link.symlink_to(base / f"matterscout-archive-linux-{arch}" / "matter-gw")
            assert not run(ok=False)[1] and link.is_symlink()
            link.unlink()
            launcher.write_text("managed")
            out, log = run()
            assert "Installed" in out and log[-1] == f"matterscout-1.2.9-linux-{arch}.tar.gz"
            installed = link.resolve(strict=True)
            assert (installed.parent / "notices/COPYING").is_file()
            run("--binary")
            assert link.resolve() == installed and launcher.read_text() == "managed"
            notice = installed.parent / "notices/COPYING"
            saved = notice.read_bytes()
            notice.unlink()
            run("--binary", ok=False)
            notice.write_bytes(saved)
            assert run("--update-from", "1.2.9")[1] == ["SHA256SUMS"]
            assert not run("--update-from", "1.2.8", ok=False)[1]
            for version in ("1.2.8", "1.2.10"):
                env["VERSION"] = version
                manifest.write_text(make_asset(root, version, arch, incorrect=True))
                if version == "1.2.8":
                    assert run("--update-from", "1.2.9")[1] == ["SHA256SUMS"]
                    assert run()[1] == ["SHA256SUMS"]
                else:
                    run("--update-from", "1.2.9", ok=False)
                    manifest.write_text(make_asset(root, version, arch, failed=True))
                    run("--update-from", "1.2.9", ok=False)
                assert link.resolve() == installed
            manifest.write_text(make_asset(root, "1.2.10", arch))
            out, log = run("--check-from", "1.2.9")
            assert out.strip() == "available 1.2.10" and log == ["SHA256SUMS"]
            run("--install-release", "1.2.9", "1.2.11", ok=False)
            assert link.resolve() == installed
            run("--install-release", "1.2.9", "1.2.10")
            out, log = run("--check-from", "1.2.10")
            assert out.strip() == "current" and log == ["SHA256SUMS"]
            assert link.resolve() != installed and installed.is_file()
            assert "1.2.10" in str(link.resolve()) and launcher.read_text() == "managed"
            link.unlink()
            launcher.unlink()
            env["VERSION"] = "1.2.9"

        if len(sys.argv) > 1:
            binary = Path(sys.argv[1]).resolve(strict=True)
            version = subprocess.check_output([binary, "--version"], text=True).split()[1]
            machine = platform.machine()
            arch = {"x86_64": "amd64", "aarch64": "arm64"}[machine]
            env.update(VERSION=version, MACHINE=machine)
            slot = base / f"matterscout-{version}-linux-{arch}"
            launcher.write_text("managed")
            if len(sys.argv) == 3:
                archive = Path(sys.argv[2]).resolve(strict=True)
                shutil.copyfile(archive, root / archive.name)
                manifest.write_text(hashlib.sha256(archive.read_bytes()).hexdigest() + "  " + archive.name + "\n")
                assert "Installed" in run()[0]
                assert link.resolve() == slot / "matter-gw"
                assert link.read_bytes() == binary.read_bytes()
                assert (slot / "notices/RUST-NOTICES.txt").is_file()
                assert run("--check", native=True) == ("current\n", ["SHA256SUMS"])
                assert run(native=True)[1] == ["SHA256SUMS"]
            else:
                slot.mkdir()
                (slot / "matter-gw").symlink_to(binary)
                link.symlink_to(slot / "matter-gw")
            env.update(VERSION="99.1.0")
            manifest.write_text(make_asset(root, "99.1.0", arch))
            previous = link.resolve()
            assert run("--check", native=True) == ("available 99.1.0\n", ["SHA256SUMS"])
            assert link.resolve() == previous
            assert "Installed" in run(native=True)[0]
            assert "99.1.0" in str(link.resolve()) and launcher.read_text() == "managed"
            if len(sys.argv) == 3:
                # Release builders already have rootless Podman. Recreate
                # the live dashboard's UID mapping using only local downloads.
                env.update(VERSION="99.2.0", MATTER_GW_ENTERED="123")
                manifest.write_text(make_asset(root, env["VERSION"], arch))
                command = ["podman", "--remote=false", "unshare", "env", "-i",
                           *[k+"="+v for k, v in env.items()], "/bin/sh", "-s", "--"]
                def entered(*args, ok=True):
                    result = subprocess.run([*command, *args], input=SCRIPT.read_bytes(), cwd=root,
                                            timeout=30, capture_output=True)
                    assert (result.returncode == 0) == ok, (args, result.stderr)
                    return result.stdout
                entered("--gateway", ok=False)
                entered("--binary", ok=False)
                assert entered("--check-from", "99.1.0") == b"available 99.2.0\n"
                entered("--install-release", "99.1.0", "99.2.0")
                assert entered("--check-from", "99.2.0") == b"current\n"
                assert link.resolve().stat().st_uid == os.getuid()
    print("Binary install and update passed on both fixture architectures.")


if __name__ == "__main__":
    main()
