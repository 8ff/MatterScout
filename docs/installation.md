# Install MatterScout on Linux

[Quick install](#quick-install) · [Radio setup](#prepare-the-usb-radio) · [Try the dashboard](#try-the-dashboard) · [Binary only](#standalone-binary) · [Migrate a gateway](operations.md#move-to-another-linux-host) · [Native builds](#build-and-test)

The packaged gateway runs the Rust controller and OpenThread Border Router (OTBR) in one rootless container. Your Linux account owns the service, settings and device records. The dashboard works with JavaScript turned off.

**Moving an existing home?** [Back up and restore the matching state](operations.md#move-to-another-linux-host) before the first start. Reusing the USB stick alone will not bring back the controller identity. Keep the original gateway stopped while its replacement is running.

## Quick install

Use a regular account in a systemd user session on **64-bit Linux**. Debian 13 is the reference host. Prepare the [USB radio](#prepare-the-usb-radio), have Bluetooth LE available on `hci0` for pairing and check that the system clock is correct.

Run `uname -m` to select the right download. Use `arm64` for `aarch64` (64-bit Raspberry Pi OS or Armbian on a ROCK Pi S) and `amd64` for `x86_64` (Intel or AMD). A 32-bit user space such as `armhf` requires a 64-bit OS installation. On memory-constrained boards, choose the prebuilt installer to avoid a local Rust build.

**Install the latest stable gateway** as your regular user. The [download script](../get.sh) detects your CPU, verifies the release file against `SHA256SUMS`, then runs the matching installer.

```sh
curl -fsSL https://raw.githubusercontent.com/8ff/MatterScout/main/get.sh | sh -s -- --gateway
```

If there is no supported stick on a fresh host, the installer starts the [setup dashboard](#try-the-dashboard) in the foreground. It leaves the gateway uninstalled. Press Ctrl+C, connect the prepared radio and rerun the command to install.

This shortcut runs a shell script from the project's main branch and trusts the same GitHub repository for the file and its checksum. To inspect the download first or verify an attestation, use the manual steps below. [Skip ahead to sign in](#after-installation) if you already ran the installer.

### Manual download

**Prebuilt installer.** Download your `.run` file and `SHA256SUMS` from [GitHub Releases](https://github.com/8ff/MatterScout/releases) into a new directory. On Debian-based systems you can download and verify both files over SSH with the following commands. Substitute your release number if necessary.

```bash
(
  set -eu
  version=0.1.1
  release="https://github.com/8ff/MatterScout/releases/download/v$version"
  file="matterscout-$version-linux-$(dpkg --print-architecture).run"
  mkdir "matterscout-$version"
  cd "matterscout-$version"
  curl -fsSLO "$release/$file"
  curl -fsSLO "$release/SHA256SUMS"
  grep -F "  $file" SHA256SUMS | sha256sum --check --strict -
)
```

Confirm the installer reports `OK`. Stop if the file is missing or fails verification. Change into the download directory, such as `cd matterscout-0.1.1`. You can also verify the [build attestation](https://docs.github.com/en/actions/how-tos/secure-your-work/use-artifact-attestations/use-artifact-attestations) with a current, signed-in GitHub CLI.

```bash
gh attestation verify "matterscout-0.1.1-linux-$(dpkg --print-architecture).run" \
  --repo 8ff/MatterScout --source-ref refs/tags/v0.1.1 \
  --signer-workflow 8ff/MatterScout/.github/workflows/release.yml
```

Run the verified installer as your regular user.

```bash
bash "matterscout-0.1.1-linux-$(dpkg --print-architecture).run"
```

**From source.** Alternatively, clone the repository or choose **Code → Download ZIP** and extract the archive. From the directory containing `Cargo.toml`, run `bash install.sh`. The first run downloads a Rust build image and compiles the locked dependencies. Both installation methods use rootless Podman and download the pinned router image on first use. Run the installer without `sudo`.

### After installation

The installer checks for missing packages and offers to install them with `sudo apt-get` on interactive Debian systems. It runs the simulator in isolation, installs the launcher and user service, then waits for the dashboard. Only a first install with no existing state directory creates an independent Thread network. The installer creates a one-time `state/.starting` marker. A restart with missing data stops for recovery. The installer leaves existing gateway data in place.

Open [http://127.0.0.1:5580/](http://127.0.0.1:5580/) on the gateway. Enter the one-time code shown in your terminal within ten minutes. For a headless machine, [tunnel the dashboard over SSH](operations.md#remote-dashboard-and-mcp). When installation output is redirected, request a code yourself.

```bash
~/.local/bin/matterscout login
```

Check **Devices** for the radio, then choose **Add device**. [Pair a device](dashboard.md#pair-a-device), give it a name and try [a first rule](../README.md#make-two-devices-work-together).

### Installed files

| Path | Purpose |
| --- | --- |
| `~/.local/bin/matterscout` | Host launcher for the running container |
| `~/.config/systemd/user/matterscout.service` | User service that starts the gateway and restarts it after a failure |
| `~/.local/share/matterscout/state/` | Private Thread data, controller identity, devices, rules, settings and access records |
| `~/.local/share/matterscout/image-id` | Exact local application image used by the service |
| `~/.local/share/matterscout/update.py` | Host helper for the [update command](operations.md#update-an-installation) |
| `~/.local/share/matterscout/installed.sha256` | Checksums of the installed launcher, service, image pin and update helper |

Run `~/.local/bin/matterscout status` to check the network and devices. Use `journalctl --user -u matterscout.service -n 50` for local troubleshooting. [Protect private data](../SECURITY.md) when asking for help.

To install without enabling or starting the service, use the following command. For a manual download or source checkout, append `--no-start` to `bash <file>.run` or `bash install.sh`.

```sh
curl -fsSL https://raw.githubusercontent.com/8ff/MatterScout/main/get.sh | sh -s -- --gateway --no-start
```

This skips the hardware checks. Stop an active installation before staging. Restore an existing gateway before invoking either installer for the first time. When ready, use `systemctl --user daemon-reload && systemctl --user enable --now matterscout.service`. For [upgrades](operations.md#update-an-installation), back up first. The installer checks the previously installed files before replacing them.

## Try the dashboard

Use either the container or the standalone binary. Both serve **[http://127.0.0.1:5580/](http://127.0.0.1:5580/)** in the foreground. On a headless host, [forward port 5580 over SSH](operations.md#remote-dashboard-and-mcp). Leave it bound to loopback and stop any previous trial first.

### Docker or Podman

```sh
docker run --rm --pull=always --read-only --cap-drop ALL -p 127.0.0.1:5580:5580 ghcr.io/8ff/matterscout:latest
```

Replace `docker` with `podman` if you prefer. The [image](https://github.com/8ff/MatterScout/pkgs/container/matterscout) supports Linux amd64 and arm64. Use `:0.1.1` to pin this release. This command shares no host devices or folders. **No USB stick detected** is expected even with a stick attached to the host. For hardware access, stop the trial and [install the managed gateway](#quick-install).

Choose **Try sample devices**. Try the wall switch, change a rule or view the Thread mesh. No sign-in is required. Anyone with access to this local port can see the same sample changes. The sample dashboard has no pairing, notifications or agent access. Use only fictional data. Ctrl+C clears the samples.

### Standalone binary

On 64-bit GNU/Linux run the [download script](../get.sh) as a regular user with `curl`, `awk`, GNU tar, coreutils and diffutils. Use an empty directory to try the dashboard.

```sh
curl -fsSL https://raw.githubusercontent.com/8ff/MatterScout/main/get.sh | sh
```

After the terminal confirms installation, start the dashboard.

```sh
~/.local/bin/matter-gw
```

The script stores the executable and notices under `~/.local/share/matterscout-native/` and links `~/.local/bin/matter-gw` to that version. It installs no service. To upgrade, run `~/.local/bin/matter-gw update` and restart the binary. The managed gateway uses a separate launcher called `matterscout`.

On startup the binary looks for a [supported USB radio](#prepare-the-usb-radio). The setup page reports a missing stick, serial access problems or multiple sticks. Choose **Check again** after making a change. If a stick is available, follow the link to set up a real gateway. In a working directory with a configured native gateway, the command can resume that gateway. Use an empty directory for samples.

### Manual and offline downloads

For a standalone executable, download the matching `.tar.gz` and `SHA256SUMS` from [Releases](https://github.com/8ff/MatterScout/releases) into a new directory. This example uses ARM64. Substitute `amd64` on Intel or AMD Linux. Check that the archive is listed as `OK` before opening it.

```sh
(
  set -eu
  file=matterscout-0.1.1-linux-arm64.tar.gz
  grep -F "  $file" SHA256SUMS | sha256sum --check --strict -
  tar -xzf "$file"
  ./matterscout-0.1.1-linux-arm64/matter-gw
)
```

For an offline container, transfer the matching `.oci` file and `SHA256SUMS` instead. Verify it in a new directory and start it with Podman.

```sh
(
  set -eu
  file=matterscout-0.1.1-linux-arm64.oci
  grep -F "  $file" SHA256SUMS | sha256sum --check --strict -
  podman run --rm --read-only --cap-drop ALL -p 127.0.0.1:5580:5580 "oci-archive:$PWD/$file"
)
```

## Prepare the host

The launcher needs Bash 5.1 or later and Python 3.9 or later. The packaged path uses [rootless Podman](https://docs.podman.io/en/latest/markdown/podman.1.html) for device permissions and a separate network namespace. OTBR can manage Thread interfaces inside the container. The controller drops its Linux capabilities and talks to Bluetooth through a host proxy filtered to BlueZ. There is no Podman socket inside the container.

The host publishes **only the dashboard and authenticated MCP** on `127.0.0.1:5580`. The router management API stays inside the container. See the [architecture diagram](architecture.md) for the boundaries.

To prepare Debian manually, use the same account that will run the service.

```bash
sudo apt-get update
sudo apt-get install podman crun slirp4netns uidmap bluez xdg-dbus-proxy python3 acl util-linux coreutils diffutils
podman info --format '{{.Host.Security.Rootless}} {{.Host.OCIRuntime.Name}}'
test -c /dev/net/tun && echo 'TUN available'
busctl --system get-property org.bluez /org/bluez/hci0 org.bluez.Adapter1 Powered
```

Look for `true crun`, `TUN available` and `b true`. The account needs subordinate UID and GID ranges, an IPv6-enabled kernel and access to `/dev/net/tun`. BlueZ provides Bluetooth LE for sending the Thread credentials to a new accessory during pairing. The USB stick handles Thread traffic afterward. Check `date -u` since the gateway validates certificate lifetimes.

### Prepare the USB radio

Connect one **base [SMLIGHT SLZB-07](https://smlight.tech/products/slzb-07)**.
The discovery code looks for `usb-SMLIGHT_SMLIGHT_SLZB-07_` under
`/dev/serial/by-id/`. Variants such as the SLZB-07Mg24 have different identifiers.

Use **OpenThread RCP** firmware with **460800 baud and hardware flow control**.
The tested setup used version 2.2.2.0. If your stick has Zigbee firmware, follow
[SMLIGHT's update instructions](https://smlight.tech/support/manuals/books/slzb-07pxmgx/page/device-update)
for your exact model before continuing. MatterScout leaves the firmware alone.
Give the gateway exclusive use of the serial port.

If your account already has read/write access, skip the permission steps. Otherwise choose one of the following. The installer can offer temporary access when a terminal is available.

* **Temporary access** lasts until the stick is unplugged.

  ```bash
  sudo setfacl -m "u:$USER:rw" /dev/serial/by-id/usb-SMLIGHT_SMLIGHT_SLZB-07_*-if00-port0
  ```

* **Persistent access** for a dedicated gateway account uses the `dialout`
  group. This grants access to other serial devices in that group too.

  ```bash
  sudo usermod -aG dialout "$USER"
  ```

  Restart both the login session and the systemd user manager, or reboot,
  before starting the gateway. Check the new group with `id -nG`.

## Start at boot

The packaged service starts when the user manager starts. For a dedicated box, grant persistent serial access and enable [lingering](https://www.freedesktop.org/software/systemd/man/latest/loginctl.html#enable-linger%20USER%E2%80%A6) so that the user manager starts at boot and stays running after logout.

```bash
sudo loginctl enable-linger "$USER"
systemctl --user status matterscout.service
```

After a reboot, check `~/.local/bin/matterscout status`. Battery-powered devices can take longer to report. [Operations](operations.md#daily-checks) covers normal use and troubleshooting.

To stop and disable the packaged service, run `systemctl --user disable --now matterscout.service`. This preserves the data and the installed files. Before retiring a host, [make a backup](operations.md#back-up-the-gateway) and keep that backup private.

---

## Build and test

**Optional native development path.** Use this section to run the controller directly from a checkout. The native command remains `matter-gw` for compatibility. A native installation keeps `state/` in the checkout and uses a separate `matter-gw-otbr` router container for real devices. Running `./install.sh` from source installs the packaged layout instead.

Use a regular Linux account with a [current stable Rust toolchain](https://rust-lang.org/tools/install/).
Use x86-64 or ARM64 Linux. Clone or extract the project into
`~/matter_gw` to use the [native user service](../deploy/matter-gw.service)
unchanged. Run the commands from the project root. The gateway stores
private data in `state/` relative to this directory.
If a ZIP extractor dropped executable permissions, run `chmod +x matter-ai`
before using the native `./matter-ai` helper.

Check that `date -u` shows the correct time for device certificate verification.
In a fresh checkout, open the setup dashboard with these commands.

```bash
sudo apt install build-essential pkg-config cmake
cargo build --release --locked
./target/release/matter-gw
```

Open [the dashboard](http://127.0.0.1:5580/) and press Ctrl+C in the terminal when finished. See [Testing MatterScout](../TESTING.md) for the accessory simulator and automated tests.

For real devices, [prepare the host](#prepare-the-host) and [radio](#prepare-the-usb-radio). This mode uses `nsenter` and the native controller joins the router's network namespace. Leave **both** `127.0.0.1:5580` and `127.0.0.1:8081` available. The second port serves an unauthenticated management API with access to Thread credentials. Keep it private.

### First start

**Use this section only for a new gateway.** If you have saved pairings,
[restore the matching radio and state](operations.md#move-to-another-linux-host).
Creating a new network cannot restore an old controller identity.

1. In a fresh checkout, start OTBR. The first start downloads the
   [pinned container image](../src/stack.rs) if it isn't cached.

   ```bash
   ./target/release/matter-gw up
   ```

2. **Only if `up` reports “No Thread network saved” on this fresh installation**,
   create the network once. You can replace `MatterScout` with a name of 1–16 UTF-8
   bytes. Resolve any startup error before continuing.

   ```bash
   ./target/release/matter-gw init MatterScout
   ```

3. Start the controller in the foreground. This first run creates the Matter
   identity. Leave the terminal open.

   ```bash
   ./target/release/matter-gw run
   ```

4. In a second terminal in the same directory, verify that Thread service
   registration is running and request a one-time sign-in code.

   ```bash
   ./target/release/matter-gw status
   ./target/release/matter-gw auth login
   ```

5. Open [the dashboard](http://127.0.0.1:5580/) and enter the code within ten
   minutes. Choose **Add device** to [pair a supported accessory](dashboard.md#pair-a-device).
   To start with the terminal instead, use `./target/release/matter-gw pair --hidden`
   and enter the setup code at the prompt. Pairing alone creates no rules.

After first setup, stop a foreground controller with Ctrl+C and run
`./target/release/matter-gw down` to stop OTBR. Resume both with
`./target/release/matter-gw serve`. This starts from saved state and will
refuse to create a new identity.

### Native user service

Use persistent serial access. After testing in the foreground, stop the
controller with Ctrl+C, stop the router and check the saved state.

```bash
./target/release/matter-gw down
./target/release/matter-gw check-state
```

Once the offline check passes, install the systemd user service.

```bash
mkdir -p "$HOME/.config/systemd/user"
install -m 0644 deploy/matter-gw.service "$HOME/.config/systemd/user/"
```

For a checkout outside `~/matter_gw`, edit `~/.config/systemd/user/matter-gw.service`
now. Adjust `WorkingDirectory`, `ExecStart` and `ExecStopPost` to match.
Enable [lingering](https://www.freedesktop.org/software/systemd/man/latest/loginctl.html#enable-linger%20USER%E2%80%A6)
to start the account's user manager at boot and keep it running after logout.

```bash
systemctl --user daemon-reload
sudo loginctl enable-linger "$USER"
systemctl --user enable --now matter-gw.service
systemctl --user status matter-gw.service
```

Allow time for OTBR to attach, then run `./target/release/matter-gw status`.
Check **Devices** for the radio and expected subscriptions. Sleepy accessories
can take longer to report. Closing the browser leaves the service running.

Next, [write a rule](rules.md), [configure notifications](notifications.md),
[connect an agent](agents.md) or [make a backup](operations.md#back-up-the-gateway).
