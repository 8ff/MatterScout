# Install MatterScout on Linux

[Quick install](#quick-install) · [USB radio](#prepare-the-usb-radio) · [Try the dashboard](#try-the-dashboard) · [Standalone binary](#standalone-binary) · [Build from source](#build-and-test)

The managed gateway runs MatterScout and OpenThread Border Router (OTBR) in a rootless Podman container. A systemd user service starts both under your Linux account.

## Quick install

Use **64-bit Linux** with a systemd user session, a [prepared SLZB-07 radio](#prepare-the-usb-radio) and port 5580 free. Debian 13 is the reference host.

The SLZB-07 handles Thread traffic. To pair new devices, use the gateway’s built-in Bluetooth LE or connect a separate USB Bluetooth LE adapter supported by Linux.

| Hardware | Operating system | Release |
| --- | --- | --- |
| Raspberry Pi or ROCK Pi S | 64-bit Raspberry Pi OS or ARM64 Armbian, respectively | `arm64` |
| Intel or AMD PC | x86-64 Linux | `amd64` |

The installer detects the architecture. On a Pi, check `dpkg --print-architecture` if unsure. An `armhf` installation needs a 64-bit OS.

**Moving a gateway?** [Export a backup and stop the old gateway](operations.md#move-to-another-linux-host) before starting the replacement.

Plug the SLZB-07 into the gateway computer. Run the installer there without `sudo` and keep the terminal open.

```sh
curl -fsSL https://raw.githubusercontent.com/8ff/MatterScout/main/get.sh | sh -s -- --gateway
```

The [script](../get.sh) downloads the latest stable installer and checks it against the release checksums. Both come from the same GitHub repository. For a specific version or a build attestation, use the [manual download](#manual-download).

On Debian, the installer lists any missing [host packages](#prepare-the-host) and asks before installing them. Without a supported radio on a fresh host, it serves the setup page only. Stop the setup page with Ctrl+C, connect the radio and rerun the installer.

### Finish setup in your browser

1. Wait for the **setup code** to appear in the terminal. On the gateway, open [http://127.0.0.1:5580/](http://127.0.0.1:5580/). To use a browser on another computer, [open an SSH tunnel](operations.md#remote-dashboard-and-mcp) first, then open the same address.
2. Enter the setup code. Choose **Start a new gateway** to create a Thread network or [**Import backup**](operations.md#move-to-another-linux-host) to keep existing pairings.
3. When the terminal prints a **sign-in code**, open the dashboard and enter it. On the gateway, choose **Open dashboard**. On a trusted network you can go straight to `http://<gateway-ip>:5580/` from another device. Replace `<gateway-ip>` with the gateway’s IPv4 address.

Both codes expire after ten minutes. If setup was interrupted before you chose a network, rerun the installer. For a running gateway, request a new sign-in code with `~/.local/bin/matterscout login`.

The live dashboard listens on all IPv4 interfaces by default. HTTP is unencrypted. To restrict it, use [**Settings → Gateway → Dashboard access**](operations.md#remote-dashboard-and-mcp).

[Pair an accessory](dashboard.md#pair-a-device). For an unattended gateway, [start the service at boot](#start-at-boot) and [enable automatic updates](operations.md#automatic-updates).

### Manual download

Download the matching `.run` file and `SHA256SUMS` from [GitHub Releases](https://github.com/8ff/MatterScout/releases). On Debian or a derivative, this example downloads both files and checks the installer against `SHA256SUMS`.

```bash
(
  set -eu
  version=0.1.6
  release="https://github.com/8ff/MatterScout/releases/download/v$version"
  file="matterscout-$version-linux-$(dpkg --print-architecture).run"
  mkdir "matterscout-$version"
  cd "matterscout-$version"
  curl -fsSLO "$release/$file"
  curl -fsSLO "$release/SHA256SUMS"
  grep -F "  $file" SHA256SUMS | sha256sum --check --strict -
)
```

Continue only if the file reports `OK`. Change into the download directory with `cd matterscout-0.1.6`. To verify the [build attestation](https://docs.github.com/en/actions/how-tos/secure-your-work/use-artifact-attestations/use-artifact-attestations), use a current GitHub CLI signed in to GitHub.

```bash
gh attestation verify "matterscout-0.1.6-linux-$(dpkg --print-architecture).run" \
  --repo 8ff/MatterScout --source-ref refs/tags/v0.1.6 \
  --signer-workflow 8ff/MatterScout/.github/workflows/release.yml
```

Run the verified installer without `sudo`, then [complete setup](#finish-setup-in-your-browser).

```bash
bash "matterscout-0.1.6-linux-$(dpkg --print-architecture).run"
```

To build the managed package locally, run `bash install.sh` from a source checkout. This uses Podman to compile the locked Rust dependencies. Both installers fetch the pinned router image if needed. The packaged installer prepares the application without network access inside the build container.

### Installed files

| Path | Purpose |
| --- | --- |
| `~/.local/bin/matterscout` | Host launcher |
| `~/.config/systemd/user/matterscout.service` | User service |
| `~/.local/share/matterscout/state/` | Private gateway data, including keys and pairings |
| `~/.local/share/matterscout/image-id` | Local image used by the service |
| `~/.local/share/matterscout/update.py` | Host helper for [updates](operations.md#update-an-installation) and shutdown for a move |
| `~/.local/share/matterscout/flash.py` | Host helper for [USB firmware](#prepare-the-usb-radio) |
| `~/.local/share/matterscout/installed.sha256` | Checksums of the launcher, service, image pin and helpers |

### Install without starting

Use `--no-start` to prepare a new host before moving the radio. This skips hardware checks and leaves the service stopped.

```sh
curl -fsSL https://raw.githubusercontent.com/8ff/MatterScout/main/get.sh | sh -s -- --gateway --no-start
```

Run `~/.local/bin/matterscout setup` to open browser setup or [import a backup from the terminal](operations.md#move-from-the-terminal). Once setup succeeds and the radio is connected, start the service.

```bash
systemctl --user daemon-reload
systemctl --user enable --now matterscout.service
```

When `~/.local/bin/matterscout ready` succeeds, run `~/.local/bin/matterscout login`.

## Try the dashboard

A standalone binary or container serves [the dashboard](http://127.0.0.1:5580/) on the local machine. For a remote machine, [forward port 5580 over SSH](operations.md#remote-dashboard-and-mcp). The sample home is shared by anyone who can reach the local port. Use fictional data.

### Docker or Podman

```sh
docker run --rm --pull=always --read-only --cap-drop ALL -p 127.0.0.1:5580:5580 ghcr.io/8ff/matterscout:latest
```

[Open the demo](http://127.0.0.1:5580/demo). For Podman, replace `docker run` with `podman run --network=slirp4netns`. You can pin the [image](https://github.com/8ff/MatterScout/pkgs/container/matterscout) to `:0.1.6`. For real devices, use the [managed gateway](#quick-install).

### Standalone binary

The [download script](../get.sh) needs `curl`, `awk`, GNU tar, coreutils and diffutils on 64-bit GNU/Linux. It installs `matter-gw` in `~/.local/bin` without creating a service.

```sh
curl -fsSL https://raw.githubusercontent.com/8ff/MatterScout/main/get.sh | sh
```

Run `~/.local/bin/matter-gw` in an empty directory to try the dashboard. In a configured gateway directory the same command can resume the saved gateway. The binary and its notices live under `~/.local/share/matterscout-native/`. See [updates](operations.md#update-an-installation).

### Manual and offline downloads

Transfer the matching archive and `SHA256SUMS` from [Releases](https://github.com/8ff/MatterScout/releases) to an empty directory. These examples use ARM64. Substitute `amd64` on Intel or AMD hosts.

**Standalone executable**

```sh
(
  set -eu
  file=matterscout-0.1.6-linux-arm64.tar.gz
  grep -F "  $file" SHA256SUMS | sha256sum --check --strict -
  tar -xzf "$file"
  ./matterscout-0.1.6-linux-arm64/matter-gw
)
```

**Podman image**

```sh
(
  set -eu
  file=matterscout-0.1.6-linux-arm64.oci
  grep -F "  $file" SHA256SUMS | sha256sum --check --strict -
  podman run --network=slirp4netns --rm --read-only --cap-drop ALL -p 127.0.0.1:5580:5580 "oci-archive:$PWD/$file"
)
```

## Prepare the host

The launcher requires Bash 5.1+, Python 3.9+, [rootless Podman](https://docs.podman.io/en/latest/markdown/podman.1.html) with crun, subordinate UID and GID ranges, IPv6 and access to `/dev/net/tun`. Keep the clock synchronized for device certificate checks.

Podman runs the gateway without root privileges. It uses `crun`, `uidmap` and `slirp4netns` to access the radio and set up the private network. The launcher uses `xdg-dbus-proxy` to restrict Bluetooth access to BlueZ. Python runs the host helper for updates and service management.

To prepare Debian manually, run these commands from the gateway account.

```bash
sudo apt-get update
sudo apt-get install --no-install-recommends podman crun slirp4netns uidmap bluez xdg-dbus-proxy python3 util-linux coreutils diffutils
podman info --format '{{.Host.Security.Rootless}} {{.Host.OCIRuntime.Name}}'
[[ -c /dev/net/tun && -r /dev/net/tun && -w /dev/net/tun ]] && echo 'TUN available'
busctl --system get-property org.bluez /org/bluez/hci0 org.bluez.Adapter1 Powered
```

Expected results are `true crun`, `TUN available` and `b true`. The last check confirms that the Bluetooth adapter `hci0` is powered on.

MatterScout uses BlueZ to discover devices and send them the Thread network credentials during pairing. If the host has multiple Bluetooth adapters, MatterScout uses only `hci0`. Paired devices keep working over Thread with Bluetooth turned off.

The dashboard uses port 5580. HTTP MCP accepts local connections only. The router API stays inside the container. See the [architecture diagram](architecture.md).

### Prepare the USB radio

Use one **[SMLIGHT SLZB-07](https://smlight.tech/products/slzb-07) base model** with OpenThread RCP firmware at 460800 baud and hardware flow control. If you already have a working Thread stick, skip flashing.

When [restoring a backup](operations.md#move-to-another-linux-host), you can use the original stick or another SLZB-07 with Thread firmware. A replacement requires MatterScout v0.1.5 or later on the destination.

### Convert a Zigbee stick to Thread

**This replaces Zigbee firmware.** Any Zigbee network using the stick will lose its coordinator. Only the base SLZB-07 is supported. Close other apps using the stick and stop the gateway if it is running.

On a new host, [install without starting](#install-without-starting) first. If you already have a managed gateway, [update](operations.md#update-an-installation) to v0.1.4 or later. Run this on the computer with the stick connected.

```sh
~/.local/bin/matterscout flash
```

The command identifies the stick and prompts you to type `FLASH` before writing. Keep it connected until verification finishes. Use `~/.local/bin/matterscout flash --check` to identify the firmware without writing. If detection or verification fails, follow [SMLIGHT’s recovery instructions](https://smlight.tech/support/manuals/books/slzb-07pxmgx/page/device-update).

For a new gateway, return to [quick install](#quick-install). The installer and automatic updates leave the radio firmware alone.

### Serial permissions

If your account lacks read/write access, the installer can offer a temporary grant. For a dedicated gateway, membership in `dialout` persists across reboots and grants access to **all** serial devices in that group.

```bash
sudo usermod -aG dialout "$USER"
```

Restart the login session and systemd user manager or reboot to apply the change. For access only until the radio is unplugged, use `setfacl` from the `acl` package.

```bash
sudo setfacl -m "u:$USER:rw" /dev/serial/by-id/usb-SMLIGHT_SMLIGHT_SLZB-07_*-if00-port0
```

## Start at boot

With persistent serial access, enable [lingering](https://www.freedesktop.org/software/systemd/man/latest/loginctl.html#enable-linger%20USER%E2%80%A6) to start the user manager at boot and keep it running after logout.

```bash
sudo loginctl enable-linger "$USER"
systemctl --user status matterscout.service
```

After a reboot, check [gateway health and subscriptions](operations.md#daily-checks). To stop automatic startup and shut down the gateway while preserving its data, run `systemctl --user disable --now matterscout.service`.

## Build and test

For native development, use [stable Rust](https://rust-lang.org/tools/install/) and a regular account. Run these commands from the repository root.

```bash
sudo apt install build-essential pkg-config cmake
cargo build --release --locked
```

For a dashboard preview, run `./target/release/matter-gw` in a fresh checkout. See [Testing MatterScout](../TESTING.md) for simulator and hardware tests. The native controller stores private data in `state/` relative to this directory. If you downloaded a ZIP, restore the executable bit on the optional helper with `chmod +x matter-ai`.

For real devices, [prepare the host and radio](#prepare-the-host). The native controller uses `nsenter` to join a separate `matter-gw-otbr` container's network namespace. Reserve port 5580 for the dashboard and loopback port 8081 for the router. **Keep 8081 private.** It serves an unauthenticated API that can expose Thread credentials.

### First start

For an existing home, [import the saved gateway](operations.md#move-to-another-linux-host). The following steps create a new one.

1. Run `./target/release/matter-gw up` to start the border router.
2. Only if it reports “No Thread network saved” on a fresh installation, run `./target/release/matter-gw init MatterScout`. You can replace `MatterScout` with a network name of 1–16 UTF-8 bytes.
3. Run `./target/release/matter-gw run` in the foreground to create the controller identity.
4. In a second terminal in the same directory, check `./target/release/matter-gw status` and request a sign-in code with `./target/release/matter-gw auth login`.

After setup, stop the foreground controller and run `./target/release/matter-gw down` to stop the router. Use `./target/release/matter-gw serve` to resume both from saved state.

### Native user service

Stop the foreground controller and router. Verify the saved state before installing the [native user service](../deploy/matter-gw.service).

```bash
./target/release/matter-gw check-state
mkdir -p "$HOME/.config/systemd/user"
install -m 0644 deploy/matter-gw.service "$HOME/.config/systemd/user/"
```

If the checkout is outside `~/matter_gw`, adjust `WorkingDirectory`, `ExecStart` and `ExecStopPost` in the installed unit. Use [lingering](#start-at-boot) for startup at boot.

```bash
systemctl --user daemon-reload
systemctl --user enable --now matter-gw.service
systemctl --user status matter-gw.service
```
