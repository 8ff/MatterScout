<h1 align="center"><img src="docs/images/cover.jpg" alt="MatterScout · Local control for Matter over Thread" width="100%"></h1>

<p align="center">
  <a href="#try-it-without-hardware"><strong>Try&nbsp;it</strong></a>&nbsp;·&nbsp;<a href="#install">Install</a>&nbsp;·&nbsp;<a href="#update">Update</a>&nbsp;·&nbsp;<a href="#device-support">Device&nbsp;support</a>
  &emsp;
  <a href="docs/rules.md">Rules</a>&nbsp;·&nbsp;<a href="docs/agents.md">MCP</a>&nbsp;·&nbsp;<a href="CONTRIBUTING.md">Contribute</a>
</p>

**MatterScout** turns a Linux computer and a USB radio into a **Matter over Thread** controller and Thread border router. Pair accessories, map the Thread network and [turn on a light when a door opens](#make-two-devices-work-together).

The Rust controller runs locally. Switches, motion timers and door rules keep working when the browser is closed or the internet goes down. You don't need a vendor hub, a cloud account or an AI service.

Manage rules in a dashboard that works without JavaScript, or give a trusted agent access through the [Model Context Protocol (MCP)](docs/agents.md). [Slack notifications](docs/notifications.md) are optional and require internet access.

[![MatterScout dashboard with switches, sensor readings, a countdown and Thread radio health](docs/images/dashboard.png)](docs/dashboard.md)

## Try it without hardware

Run one command with Docker on **x86-64 or ARM64 Linux**, including a Raspberry Pi with a 64-bit OS. You can replace `docker` with `podman`. The [image](https://github.com/8ff/MatterScout/pkgs/container/matterscout) includes the controller and border router. No Rust build, USB access or account is needed for the trial.

```sh
docker run --rm --network none --cap-drop ALL ghcr.io/8ff/matterscout:latest check
```

The simulator pairs a virtual accessory, presses a button, tests a motion timer and reconnects after a power cycle. Look for **Passed**. It uses IPv6 loopback, removes its temporary data and exits. It opens no dashboard or host ports.

**No container engine?** [Run the standalone binary](docs/installation.md#try-the-simulator) or [preview the dashboard](docs/dashboard.md). Developers can also [build from source](docs/installation.md#build-and-test).

## Install

For real devices, use **64-bit Linux** with a systemd user session, a **base SMLIGHT SLZB-07** running [OpenThread RCP firmware](docs/installation.md#prepare-the-usb-radio) and **Bluetooth LE** for initial pairing. Debian 13 is the reference host.

**Already running MatterScout?** [Update in place](#update) or [restore your network and pairings](docs/operations.md#move-to-another-linux-host) before starting on a new host.

Download the [release checksums](https://github.com/8ff/MatterScout/releases/download/v0.1.0/SHA256SUMS) and **one installer** into an empty directory.

| Machine | `uname -m` | [v0.1.0](https://github.com/8ff/MatterScout/releases/tag/v0.1.0) installer |
| --- | --- | --- |
| 64-bit Raspberry Pi or ROCK Pi S | `aarch64` | [Linux ARM64](https://github.com/8ff/MatterScout/releases/download/v0.1.0/matterscout-0.1.0-linux-arm64.run) |
| Intel or AMD PC | `x86_64` | [Linux amd64](https://github.com/8ff/MatterScout/releases/download/v0.1.0/matterscout-0.1.0-linux-amd64.run) |

On Debian, Raspberry Pi OS or Armbian, run these commands in that directory as your regular user.

```bash
file="matterscout-0.1.0-linux-$(dpkg --print-architecture).run"
sha256sum --check --strict --ignore-missing SHA256SUMS && bash "$file"
```

The installer can ask for missing packages and USB access. It tests the image and starts a user service running the controller and border router together in rootless Podman. The [installation guide](docs/installation.md#quick-install) includes a terminal-only download, attestation verification and source installs.

Open [the dashboard](http://127.0.0.1:5580/) on the gateway or use an [SSH tunnel](docs/operations.md#remote-dashboard-and-mcp) from another computer. Enter the code printed in your terminal. Use `~/.local/bin/matterscout login` for a new code. Choose **Add device** to [pair your first accessory](docs/dashboard.md#pair-a-device).

[Installation and radio setup](docs/installation.md) · [Run on a dedicated machine](docs/installation.md#start-at-boot) · [Troubleshooting](docs/operations.md#troubleshooting)

## Update

Run `matterscout update --check` to see whether a newer stable release is available. After [backing up the gateway](docs/operations.md#back-up-the-gateway), run the following command as the user who installed it.

```bash
matterscout update
```

The updater verifies the download and runs the simulator before switching versions. A running gateway restarts briefly. A stopped gateway stays stopped. MatterScout checks GitHub only when you ask.

If `~/.local/bin` is outside your `PATH`, use `~/.local/bin/matterscout update`. See the [upgrade guide](docs/operations.md#update-an-installation) for older launchers, native builds and recovery.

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

In **Rules → Devices and examples**, find a contact sensor that lists `opened` and a light or plug that lists `turn_on`. Paste this example into **Rules → New rule**. Replace `Entry door` and `Entry light` with the exact names shown there, including the output number if the plug has several outlets.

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
