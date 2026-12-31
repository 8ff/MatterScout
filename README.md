<h1 align="center"><img src="docs/images/cover.jpg" alt="MatterScout · Local control for Matter over Thread" width="100%"></h1>

[**Install a gateway**](#install-a-gateway) · [Try it without hardware](#try-it-without-hardware) · [Standalone binary](#standalone-binary)

**MatterScout** turns a Linux computer and a USB radio into a Matter controller and Thread border router. Use the local dashboard to pair devices, set up rules and map your Thread network.

Rules run on the gateway, even when the internet is down. No cloud account or separate hub is required.

## Install a gateway

Use a [Raspberry Pi, ROCK Pi S or PC](docs/installation.md#quick-install) running 64-bit Linux (ARM64 or x86-64) with a systemd user session.

**Moving an existing gateway?** [Export a backup and stop the old gateway](docs/operations.md#move-to-another-linux-host) before moving the radio.

### 1. Connect the USB radio

Plug in the base [SMLIGHT SLZB-07](https://smlight.tech/products/slzb-07) with [OpenThread RCP firmware](docs/installation.md#prepare-the-usb-radio). The stick handles Thread traffic. Pairing uses the gateway’s built-in Bluetooth LE or a separate USB Bluetooth LE adapter.

### 2. Run the installer on the gateway

Make sure port 5580 is free. Run the command below without `sudo` and keep the terminal open.

```sh
curl -fsSL https://raw.githubusercontent.com/8ff/MatterScout/main/get.sh | sh -s -- --gateway
```

The [installer](get.sh) sets up the latest stable release as a systemd user service. On Debian, it asks before installing [missing packages](docs/installation.md#prepare-the-host) such as Podman and BlueZ.

### 3. Open the dashboard

If your browser is on another computer, open a terminal there and [forward port 5580](docs/operations.md#remote-dashboard-and-mcp). Replace `operator@gateway.example` with your gateway’s SSH login and leave the tunnel open.

```sh
ssh -o ExitOnForwardFailure=yes -N -L 127.0.0.1:5580:127.0.0.1:5580 operator@gateway.example
```

When the installer prints a **setup code**, open [http://127.0.0.1:5580/](http://127.0.0.1:5580/) and enter it. Choose **Start a new gateway** or **Import backup**.

Once the gateway starts, the installer prints a **sign-in code**. Choose **Open dashboard** and enter this second code.

To [start at boot](docs/installation.md#start-at-boot) and keep the gateway running after you log out, run `sudo loginctl enable-linger "$USER"` on the gateway.

[Installation guide](docs/installation.md) · [Release downloads](https://github.com/8ff/MatterScout/releases) · [Build from source](docs/installation.md#build-and-test)

## Try it without hardware

Run a simulated home on x86-64 or ARM64 Linux with Docker or [Podman](docs/installation.md#docker-or-podman).

```sh
docker run --rm --pull=always --read-only --cap-drop ALL -p 127.0.0.1:5580:5580 ghcr.io/8ff/matterscout:latest
```

If Docker is running on another computer, [open an SSH tunnel](docs/operations.md#remote-dashboard-and-mcp) first. Then [open the demo](http://127.0.0.1:5580/demo).

[![MatterScout dashboard with switches, sensor readings and a motion timer](docs/images/dashboard.png)](docs/dashboard.md)

## Standalone binary

The [standalone installer](docs/installation.md#standalone-binary) puts `matter-gw` in `~/.local/bin` without creating a service.

```sh
curl -fsSL https://raw.githubusercontent.com/8ff/MatterScout/main/get.sh | sh
```

Run `~/.local/bin/matter-gw` in an empty directory to open the [dashboard](http://127.0.0.1:5580/).

## Device support

MatterScout supports **Matter over Thread** accessories that pair over Bluetooth LE. [Tested IKEA devices](docs/dashboard.md#tested-models) include the BILRESA switch, GRILLPLATS plug, MYGGBETT contact sensor, MYGGSPRAY motion sensor and TIMMERFLOTTE temperature and humidity sensor.

[Supported features](docs/dashboard.md#supported-devices) · [Request device support](CONTRIBUTING.md#request-device-support)

## Automation rules

In **Rules → New rule**, choose an event and an action. You can turn on a light when the door opens, switch it off after a room stays empty or [send a notification](docs/notifications.md).

[Preview and edit rules](docs/rules.md) in the dashboard or connect a [trusted MCP client](docs/agents.md). Renaming a device preserves its rules.

| Thread mesh | Rule editor |
| --- | --- |
| [![Thread map showing parent routers and radio links](docs/images/mesh.png)](docs/dashboard.md#read-the-thread-mesh) | [![Motion rule with a delayed shutoff](docs/images/rules.png)](docs/rules.md) |

## Update

On a managed gateway, choose **Settings → Gateway → Enable automatic updates**. MatterScout checks GitHub daily, installs stable releases and briefly restarts the gateway. Automatic updates are off by default.

To update manually, choose **Check for updates** in the same panel or use the [terminal commands](docs/operations.md#update-an-installation). Restart a standalone binary after updating.

## License

[GPL-3.0-or-later](LICENSE) · [Third-party notices](THIRD_PARTY.md) · [Security](SECURITY.md) · [Contributing](CONTRIBUTING.md)

MatterScout is an independent project built with [rs-matter](https://github.com/project-chip/rs-matter) and [OpenThread](https://openthread.io/).
