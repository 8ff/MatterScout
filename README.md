<h1 align="center"><img src="docs/images/cover.jpg" alt="MatterScout · Local control for Matter over Thread" width="100%"></h1>

**MatterScout** lets you control Matter over Thread devices from your browser, even offline.

[**Install on Linux**](#install-a-gateway) · [**Try the demo**](#try-it-without-hardware)

## Install a gateway

[Moving or replacing a USB stick? Restore your gateway from a backup.](docs/operations.md#move-to-another-linux-host)

**1. Plug in the USB stick.**

- **Computer** — [PC, Raspberry Pi or ROCK Pi S](docs/installation.md#quick-install) running 64-bit Linux with systemd
- **USB stick** — [SMLIGHT SLZB-07](https://smlight.tech/products/slzb-07) base model with OpenThread RCP firmware. [Flash a new stick](docs/installation.md#prepare-the-usb-radio)
- **Pairing** — Built-in Bluetooth LE or a USB Bluetooth LE adapter

**2. Install MatterScout on the PC or Pi.**

<details>
<summary>Setting up a Pi from another computer? Connect over SSH for setup.</summary>

Open a terminal on the computer with your browser. Replace `user` with your gateway’s Linux username and `host` with its IP address or hostname.

```sh
ssh -o ExitOnForwardFailure=yes -L 127.0.0.1:5580:127.0.0.1:5580 user@host
```

Run the installer below in this window. Keep SSH open until you’ve chosen a network or imported a backup.

</details>

Make sure port 5580 is free. Run this in a terminal without `sudo` and leave it open.

```sh
curl -fsSL https://raw.githubusercontent.com/8ff/MatterScout/main/get.sh | sh -s -- --gateway
```

On Debian, review the [required packages](docs/installation.md#prepare-the-host) when prompted.

**3. When the setup code appears, open [http://127.0.0.1:5580/](http://127.0.0.1:5580/).**

- Enter the code from the terminal and choose **Start a new gateway** or **Import backup**.
- When the terminal prints a **sign-in code**, open the dashboard and enter it.

**On your phone or another computer**, open `http://<gateway-ip>:5580/` using the gateway’s IPv4 address. The live dashboard listens on all IPv4 interfaces by default. HTTP is unencrypted. Use a trusted network. [Change the port or switch to local only](docs/operations.md#remote-dashboard-and-mcp) in **Settings → Gateway**.

[Pair a device](docs/dashboard.md#pair-a-device) · [Start at boot](docs/installation.md#start-at-boot) · [Installation guide](docs/installation.md) · [Troubleshooting](docs/operations.md#troubleshooting)

## Try it without hardware

Run **one** option in a Linux terminal (x86-64 or ARM64). If your browser is on another computer, [open an SSH tunnel](docs/operations.md#remote-dashboard-and-mcp) first.

### Docker

```sh
docker run --rm --pull=always --read-only --cap-drop ALL -p 127.0.0.1:5580:5580 ghcr.io/8ff/matterscout:latest
```

[Using Podman?](docs/installation.md#docker-or-podman)

### Standalone binary

No Docker? [Install the binary](docs/installation.md#standalone-binary) and run it in a temporary folder.

```sh
curl -fsSL https://raw.githubusercontent.com/8ff/MatterScout/main/get.sh | sh &&
  (demo=$(mktemp -d) && cd "$demo" && ~/.local/bin/matter-gw)
```

[**Open the demo**](http://127.0.0.1:5580/demo). If the setup page opens, choose **Try sample devices**.

[![MatterScout dashboard with switches, sensor readings and a motion timer](docs/images/dashboard.png)](docs/dashboard.md)

## Devices and rules

Use [**Rules → New rule**](docs/rules.md) to [turn on a light when someone enters a room](docs/rules.md#motion-lighting) or [send a notification when a door opens](docs/notifications.md).

[Tested devices](docs/dashboard.md#tested-models) · [Request device support](CONTRIBUTING.md#request-device-support) · [Thread map](docs/dashboard.md#read-the-thread-mesh) · [AI assistants](docs/agents.md) · [Backups](docs/operations.md#back-up-the-gateway)

## Update

Automatic updates are off by default. Choose **Settings → Gateway → Enable automatic updates**. The gateway checks daily and restarts briefly after installing a new release.

[Manual updates](docs/operations.md#update-an-installation) · [Release downloads](https://github.com/8ff/MatterScout/releases) · [Build from source](docs/installation.md#build-and-test)

## License

[GPL-3.0-or-later](LICENSE) · [Third-party notices](THIRD_PARTY.md) · [Security](SECURITY.md) · [Contributing](CONTRIBUTING.md)

MatterScout is an independent project built with [rs-matter](https://github.com/project-chip/rs-matter) and [OpenThread](https://openthread.io/).
