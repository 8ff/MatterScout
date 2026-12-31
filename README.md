<h1 align="center"><img src="docs/images/cover.jpg" alt="MatterScout · Local control for Matter over Thread" width="100%"></h1>

<p align="center">
  <a href="#try-it-without-hardware"><strong>Try&nbsp;it</strong></a>&nbsp;·&nbsp;<a href="#download-just-the-binary">Binary</a>&nbsp;·&nbsp;<a href="#run-a-gateway-with-real-devices">Install</a>&nbsp;·&nbsp;<a href="#update">Update</a>&nbsp;·&nbsp;<a href="#device-support">Device&nbsp;support</a>
  &emsp;
  <a href="docs/rules.md">Rules</a>&nbsp;·&nbsp;<a href="docs/agents.md">MCP</a>&nbsp;·&nbsp;<a href="CONTRIBUTING.md">Contribute</a>
</p>

**MatterScout** turns a Linux computer and a USB radio into a **Matter over Thread** controller and Thread border router. Pair accessories, map the Thread network and [turn on a light when a door opens](#make-two-devices-work-together).

The Rust controller runs locally. Switches, motion timers and door rules keep working when the browser is closed or the internet goes down. You don't need a vendor hub, a cloud account or an AI service.

Manage rules in a dashboard that works without JavaScript, or give a trusted agent access through the [Model Context Protocol (MCP)](docs/agents.md). [Slack notifications](docs/notifications.md) are optional and require internet access.

## Try it without hardware

On **x86-64 or ARM64 Linux**, including 64-bit Raspberry Pi OS and Armbian, run the command below. You can replace `docker` with `podman`. The dashboard works without a USB stick, Bluetooth or a GitHub account.

```sh
docker run --rm --pull=always --read-only --cap-drop ALL -p 127.0.0.1:5580:5580 ghcr.io/8ff/matterscout:latest
```

Open **[http://127.0.0.1:5580/](http://127.0.0.1:5580/)** on the same computer. If you're running on a Pi, [forward the port over SSH](docs/operations.md#remote-dashboard-and-mcp) from your laptop. Keep the terminal open.

1. You'll see **No USB stick detected**. This command shares no USB devices with the container, even if one is plugged into the host.
2. Choose **Try sample devices**. On **Wall switch**, choose **Press 1** to turn the light off and **Press 2** to turn it back on. Open **Events** to see what happened.
3. Press Ctrl+C in the terminal to stop. Sample changes disappear when the process exits.

[![MatterScout dashboard with switches, sensor readings, a countdown and Thread radio health](docs/images/dashboard.png)](docs/dashboard.md)

## Install

### Download just the binary

Run as your regular user on x86-64 or ARM64 GNU/Linux. The [download script](get.sh) selects the latest stable release, checks its SHA-256 checksum and installs `~/.local/bin/matter-gw`. It leaves services and USB devices alone.

```sh
curl -fsSL https://raw.githubusercontent.com/8ff/MatterScout/main/get.sh | sh
```

To open the same [dashboard](http://127.0.0.1:5580/), run the binary from an empty directory. A configured native gateway resumes from its own directory.

```sh
~/.local/bin/matter-gw
```

### Run a gateway with real devices

Use a **base [SMLIGHT SLZB-07](https://smlight.tech/products/slzb-07)** with [OpenThread RCP firmware](docs/installation.md#prepare-the-usb-radio), Bluetooth LE for pairing and a Linux systemd user session. Debian 13 is the reference host. The [installation guide](docs/installation.md#quick-install) covers 64-bit Raspberry Pi and ROCK Pi S boards, manual downloads and build verification.

**Moving an existing home?** [Restore your network and pairings](docs/operations.md#move-to-another-linux-host) before installing. A fresh installation with the radio attached creates a new Thread network.

Stop the trial with Ctrl+C, connect the stick and run this as your regular user on the gateway.

```sh
curl -fsSL https://raw.githubusercontent.com/8ff/MatterScout/main/get.sh | sh -s -- --gateway
```

The installer can ask for missing packages and USB access. It starts the controller and border router together in rootless Podman as a user service. On a fresh host without a stick, it opens the setup page instead. Stop it with Ctrl+C and rerun the command with the stick connected.

Open [the dashboard](http://127.0.0.1:5580/) locally or through an [SSH tunnel](docs/operations.md#remote-dashboard-and-mcp) and enter the one-time code from the terminal. Run `~/.local/bin/matterscout login` for a new code. Choose **Add device** to [pair your first accessory](docs/dashboard.md#pair-a-device).

[Start at boot](docs/installation.md#start-at-boot) · [Troubleshooting](docs/operations.md#troubleshooting) · [Build from source](docs/installation.md#build-and-test)

## Update

For a managed gateway, [make a backup](docs/operations.md#back-up-the-gateway), then run this as the user who installed it.

```sh
~/.local/bin/matterscout update
```

The updater verifies the latest stable release and tests it before switching. A running gateway restarts briefly. A stopped gateway stays stopped. If `~/.local/bin` is on your `PATH`, use `matterscout update`.

For a [standalone binary installed with get.sh](#download-just-the-binary), run `~/.local/bin/matter-gw update` and restart it. For the container trial, rerun the [Docker command](#try-it-without-hardware). See [updates and recovery](docs/operations.md#update-an-installation) for details.

## Device support

MatterScout pairs **Matter-over-Thread accessories with Bluetooth LE setup**. It checks the device against a [local set of production trust roots](src/native/trust/README.md) and discovers what each endpoint offers. It does not check revocations online. There is no brand allowlist. Wi-Fi, Ethernet and Zigbee pairing are outside this release.

| What the device offers | What you can do |
| --- | --- |
| On/Off | Switch a light, relay or plug and verify the result. |
| Buttons, motion and recognized door or window contacts | Control power with a press, a door opening or a motion timer. |
| Sensors and meters | See temperature and humidity. Check battery, illuminance, power and energy where available. |
| Other features | Keep the device paired and inspect what it advertises. |

The [tested models](docs/dashboard.md#tested-models) include five IKEA accessories. For other products, compare their [supported features](docs/dashboard.md#supported-devices). A bulb may switch on and off even though brightness and color controls are unavailable.

**Missing a control or reading?** Open **Devices → Details → Preview support report**. Review the model and capability IDs, then choose **Download JSON**. MatterScout never uploads the report. Attaching it to a [device support request](CONTRIBUTING.md#request-device-support) is optional. All screenshots here use fictional devices.

## Make two devices work together

Once you’ve paired a contact sensor and a light or plug, open **Rules → Devices and examples**. Find the sensor that lists `opened` and a light or plug that lists `turn_on`. Paste this example into **Rules → New rule**. Replace `Entry door` and `Entry light` with the exact names shown there, including the output number if the plug has several outlets.

```json
{
  "when": { "device": "Entry door", "event": "opened" },
  "then": { "turn_on": "Entry light" }
}
```

Choose **Check syntax** to preview the action and review any warnings, then **Save**. With the door closed and the light off, open the door and check **Events → All devices** for the sensor report and the light's response. Add a [second rule](docs/rules.md#door-and-window-rules) to switch off on close. Renaming a device keeps its rules working.

| [Explore the Thread mesh](docs/dashboard.md#read-the-thread-mesh) | [Edit and preview rules](docs/rules.md) |
| --- | --- |
| [![Thread map showing radio links and parent routers](docs/images/mesh.png)](docs/images/mesh.png) | [![Rule preview with the motion delay before saving](docs/images/rules.png)](docs/images/rules.png) |

### Manage rules with an AI agent

A [one-time MCP invite](docs/agents.md#invite-a-trusted-agent) grants **30 minutes of write access** once claimed. A remote model may receive device names, rooms, readings and rules. Only invite an agent you trust to create, edit or delete rules, even when you ask for a preview.

> Show me how to turn off the entry light when the entry door closes. Check for conflicts with my motion rules and wait for my approval before saving.

You can review saved rules in the dashboard. They keep running locally after the agent disconnects.

## Guides

- [Dashboard and pairing](docs/dashboard.md) · [Rules](docs/rules.md) · [Slack and local notifications](docs/notifications.md)
- [Agent access](docs/agents.md) · [Backups and troubleshooting](docs/operations.md) · [Security and private data](SECURITY.md)
- [Architecture](docs/architecture.md) · [Tests](TESTING.md) · [Contributing](CONTRIBUTING.md)

## License

MatterScout is free software under the [GNU General Public License, version 3](LICENSE) or, at your option, any later version (`GPL-3.0-or-later`). It comes without warranty. See [third-party notices](THIRD_PARTY.md).

MatterScout is an independent project built with [rs-matter](https://github.com/project-chip/rs-matter) and [OpenThread](https://openthread.io/).
