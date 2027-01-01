# Dashboard and devices

[MatterScout](../README.md) · [Rules](rules.md) · [Notifications](notifications.md) · [Agents](agents.md)

On a trusted network, open `http://<gateway-ip>:5580/` using the gateway’s IPv4 address. On the gateway itself, open [http://127.0.0.1:5580/](http://127.0.0.1:5580/). The dashboard works without JavaScript. Rules keep running when you close your browser.

**Settings → Gateway → Dashboard access** lets you [change the HTTP port or switch to local only](operations.md#remote-dashboard-and-mcp). HTTP is unencrypted.

[Sign in](#sign-in) · [Check gateway health](#check-gateway-health) · [Pair a device](#pair-a-device) · [Watch events](#watch-events) · [Read the Thread mesh](#read-the-thread-mesh)

## USB radio status

For real accessories, connect one [supported radio](installation.md#prepare-the-usb-radio) and use the managed gateway. The [demo](installation.md#try-the-dashboard) runs without hardware.

On an installed gateway, reconnect its stick and check [serial permissions](installation.md#prepare-the-usb-radio). Unplugging clears temporary access. The gateway retries automatically. To use a different stick, [import a backup on a fresh installation](operations.md#move-to-another-linux-host).

## Sign in

On a new gateway, use the installer’s **setup code** to [create a network or import a backup](installation.md#finish-setup-in-your-browser). Once the gateway starts, choose **Open dashboard** and sign in with the **second code** from the terminal.

To add another browser, choose **Settings → Access → Browsers → Get a sign-in code** in a signed-in browser or request a code from the gateway terminal.

| Installation | Get a sign-in code | Sign out all browsers |
| --- | --- | --- |
| Managed gateway | `~/.local/bin/matterscout login` | `~/.local/bin/matterscout auth logout` |
| Standalone binary, in the gateway’s working directory | `~/.local/bin/matter-gw auth login` | `~/.local/bin/matter-gw auth logout` |
| Source build, in the project directory | `./matter-ai login` | `./matter-ai logout` |

Enter the code and choose **Sign in**. Spaces, hyphens and letter case don’t matter. The code expires after one use, 10 minutes or eight incorrect attempts. Issuing another code cancels the previous one. Keep codes private. Anyone signed in can control devices and export a backup.

Browser sessions last up to 30 days across gateway restarts. Use the same address when you return. Switching between the local address and the gateway’s network address requires a separate sign-in.

- **Settings → Access → Sign out** ends this session.
- **Settings → Access → Browsers → Sign out all browsers** ends every browser session and cancels pending sign-in codes. [Agent access](agents.md) is separate.
- **Settings → Appearance** changes the theme for this browser only. [Notifications](notifications.md) apply across the gateway.

## Check gateway health

In **Settings**, the running version appears beside **Gateway**. Choose **Check gateway health** to see the version, Thread status, Bluetooth availability and Thread service registrations. A registration can outlast a connection. Check [device status](#understand-device-status) for current reports.

- On the managed systemd service or a standalone binary installed by `get.sh`, **Check for updates** contacts GitHub and lets you review the release before [installing it](operations.md#update-an-installation).
- On a managed service, **Enable automatic updates** installs stable releases and restarts the gateway when needed. Choose **Disable automatic updates** to stop [scheduled checks](operations.md#automatic-updates).
- **Settings → Move or back up your gateway → Export a backup** lets you download an [encrypted backup](operations.md#back-up-the-gateway). Keep the passphrase safe.
- **Settings → Gateway → Stop this gateway for a move** stops the managed gateway and disables automatic startup. Use the same browser within 15 minutes of export, before making further changes. The stop control is available only under systemd. Follow the [migration guide](operations.md#move-to-another-linux-host) before moving the radio.

## Supported devices

Look for **Matter over Thread** with **Bluetooth LE setup**. MatterScout uses Bluetooth for pairing and Thread for everyday control. It doesn’t pair Zigbee or Matter-over-Wi-Fi accessories.

The device’s certificate chain must match one of the gateway’s [production trust roots](../src/native/trust/README.md). The gateway checks a local snapshot without an online revocation check.

Open **Details** for readings and **Rules → Devices and examples** for events and actions. A device can pair even if MatterScout can’t use its features yet. You can keep it paired and [request support](#request-support-for-a-device).

| Feature | What MatterScout can do |
| --- | --- |
| On/Off | Switch a light, relay or plug and verify the result. The endpoint must accept both On and Off. Dimming and color controls are unavailable. |
| Buttons | Use single and double presses on switches that support Matter’s `MultiPressComplete` event and a press count of at least two. |
| Occupancy | Detect motion and start a [shutoff timer](rules.md#motion-lighting) when the sensor reports clear. |
| Boolean State | Show changes and send notifications. Only a [recognized contact](rules.md#door-and-window-rules) can switch power on open or close. |
| Temperature and humidity | Show live readings and changes in **Events**. |
| Battery, illuminance, power and energy | Use **Read now** to check available readings such as charge, voltage, lux, watts or imported energy. |

### Tested models

These IKEA models have been tested with MatterScout. Each link opens the manufacturer’s manual.

| Model | Open the Matter pairing window | What to check in MatterScout |
| --- | --- | --- |
| [BILRESA dual button](https://www.ikea.com/us/en/manuals/bilresa-remote-control-white-smart-dual-button__AA-2664471-1-100.pdf#page=4) | Press the system button once. | Check both buttons in **Events**. Single and double presses can control power. |
| [GRILLPLATS plug](https://www.ikea.com/us/es/manuals/grillplats-enchufe-inteligente__AA-2694229-1-2.pdf#page=4) | Plug it in or press the on/off button once. | Use **On** and **Off**. Choose **Read now** for power and energy measurements when available. |
| [MYGGBETT door/window sensor](https://www.ikea.com/us/en/manuals/myggbett-door-window-sensor-smart__AA-2664591-1-100.pdf#page=4) | Press the system button once. | Move the magnet away and back. Check for **Opened** and **Closed**. |
| [MYGGSPRAY motion sensor](https://www.ikea.com/us/en/manuals/myggspray-wireless-motion-sensor-smart__AA-2664594-1-100.pdf#page=4) | Press the system button once. | Check for motion and a later clear report. **Read now** can also show illuminance in lux. |
| [TIMMERFLOTTE temperature and humidity sensor](https://www.ikea.com/gb/en/manuals/timmerflotte-temperature-humidity-sensor-smart__AA-2662110-1-100.pdf#page=3) | Press the system button once. | Check temperature and relative humidity. |

## Pair a device

Bring one unpaired accessory close to the gateway’s Bluetooth adapter and open its Matter pairing window. See the [tested models](#tested-models) or the device manual. On accessories that offer both Wi-Fi and Thread, select Thread first.

Open **Add device**. If you’re unsure whether the accessory is in pairing mode, **Scan nearby devices** listens for Matter advertisements over Bluetooth for 10 seconds. Model names are hints. Use the code on the accessory to pair it.

| Input | How to pair |
| --- | --- |
| Manual code | Enter all 11 or 21 digits, including leading zeros. Spaces and hyphens are optional. Choose **Start pairing**. |
| Decoded QR text | Paste the full `MT:` string, including punctuation. Choose **Start pairing**. |
| QR photo | Expand **Pair from a QR photo**, select a JPEG or PNG and choose **Pair from photo**. |

The dashboard masks typed codes and pasted QR text. Keep codes and photos private. Use a clear photo of one QR code with the Matter logo and a white margin. Photos must be 32–8,192 pixels per side, up to 25 megapixels and 8 MiB. The gateway decodes the photo locally and discards it.

Pairing can take up to five minutes. Keep the accessory nearby while MatterScout verifies it, connects it to Thread and discovers its features. You can return to **Add device** to check progress. Once paired, choose **Name this device** or **Open device**. New devices have no rules assigned.

To pair from a terminal, run `~/.local/bin/matterscout pair --hidden` on the managed gateway or `./target/release/matter-gw pair --hidden` in a source checkout. Only one pairing can run at a time across the dashboard and terminal.

### If pairing stops

- **No nearby device** — Check [Gateway health](#check-gateway-health). If Bluetooth is unavailable, [check the host’s `hci0` adapter](installation.md#prepare-the-host). Otherwise, wake the accessory, move it closer and reopen its pairing window.
- **Verification failed** — Check the setup code, the gateway’s clock and the [device requirements](#supported-devices).
- **Setup needs attention** — Check **Devices** before pairing again. **Pending** means the gateway reserved a node number. If setup was interrupted, allow at least 4 minutes and 5 seconds from the reservation, then wake the accessory and choose **Details → Retry discovery**.

## Name devices and buttons

Open **Devices → Details → Name and room**. Name the device for what it controls, such as `Entry light` for a plug powering a lamp. The room is optional. Clear the name to use the product name.

For a remote, open **Events** under **Button names** and press each button to identify its number. Give each button a distinct label or leave it blank to keep its default, such as `Button 1`. Choose **Save changes**.

Names can contain up to 64 characters, rooms 48 and button labels 32. Renaming updates [rule descriptions](rules.md) without changing what the rules do. The gateway stores names locally. [Authorized agents](agents.md#choose-a-connection) can read them and [notifications](notifications.md) can include them.

## Switch a light, plug or relay

On **Devices**, find the accessory and select the correct output if it has several. Choose **On** or **Off**. The gateway reads back the state before showing **Power change confirmed**.

For an unconfirmed change, use **Details → Read now** before retrying. If you see **Controls unavailable**, check the subscriptions in **Details** and wait for a power report. A device recovering from a power loss can take time to rejoin Thread.

## Watch events

In **Events**, select a device to identify a button or check a sensor. If you have more than four devices, open **Filter events** first. The device list stays open until you choose a device or go back. Select **All devices** to see a rule’s trigger and the resulting power report together.

- **Events** refreshes every three seconds. The gateway keeps the latest 64 changes across all devices in memory until it restarts. A connected remote may show **No press yet**.
- **Devices** refreshes every 12 seconds and shows up to eight recent changes. **Pause refresh** holds the page still until you choose **Resume refresh**. The gateway keeps processing reports.
- **Details → Read now** requests current values, including battery or meter readings where available. **Direct reading** shows the age of that snapshot. Sleeping devices may take up to a minute to reply.

## Understand device status

A subscription can carry live reports for several functions. The dashboard tracks each function separately. A remote can report each button separately. The online count excludes the USB gateway and devices without supported live reports.

| Status | What it means |
| --- | --- |
| **Online** | All supported subscriptions are active. |
| **Partial** | Some reports are missing. Open **Details** to see which subscriptions are active. |
| **Offline** | No supported subscription is active. The device may still be reconnecting. |
| **Paired** | The device has no supported live reports. **Read now** appears if measurements are available on request. |
| **Pending** | Setup is incomplete. Wake the device and [retry discovery](#if-pairing-stops). |

## Request support for a device

If a control, reading or rule event is missing, open **Devices → Details → Preview support report**. Keep the device nearby and awake. The preview is read-only.

**Used by MatterScout** lists features the gateway uses for readings, controls or events. **Also advertised** lists other features the device reports. The full report includes numeric IDs even for features without a known name.

[![Example support report showing On/off and Level control](images/support.png)](images/support.png)

**Download JSON** saves `matterscout-device-report.json` locally. The report omits names, unique device identifiers, setup codes and live readings. MatterScout never uploads it.

Review the file before attaching it to a [device support request](../CONTRIBUTING.md#request-device-support). GitHub issues are public and attachments upload as soon as you select them. A partial report can help. If the device can’t pair or respond, include its model and a public product link. Keep QR labels and setup codes private.

## Read the Thread mesh

![Example map with two routers and a remote that changed parents](images/mesh.png)

**Thread mesh** shows which radios can hear each other. A plug may relay traffic from a sensor to the gateway. Spacing is schematic. Select a device name for details.

| What you see | How to read it |
| --- | --- |
| Solid line | A link between routers. |
| Dashed line | An end device and its current parent router. |
| Link quality | 1 to 3, with 3 strongest. In and out refer to the router in **Connection**. Bars show the weaker direction when both are available. |
| RSSI | Signal strength at the receiver. A reading of −55 dBm is stronger than −75 dBm. |
| Age | How long before the survey the receiver last heard its neighbor. A dash means the reading is missing. |
| Location unknown | The survey could not match this paired device to a single radio. Check **Devices** for its report status. |

A survey can show routers before sleeping sensors respond. The page checks progress every three seconds and keeps the previous map visible during a refresh.

- **Refresh** reuses the same survey across tabs for 30 seconds unless the device list changes.
- **Start live** checks again 60 seconds after each completed survey.
- **Pause live** or leave the page to stop updates in that tab.

The timestamp marks the survey start in UTC. If a known device changes parents, the next survey names both parents below the map. Thread router numbers can change. For terminal commands, use the Matter node number marked **#**.

## Terminal controls

Use the account that installed the gateway. For a native installation, run these commands in the directory containing `state/`. Replace the first line with `gw="$HOME/.local/bin/matter-gw"` for a standalone binary or `gw=./target/release/matter-gw` for a source build.

```bash
gw="$HOME/.local/bin/matterscout"
"$gw" status
"$gw" nodes
"$gw" watch
```

Press Ctrl+C to exit `watch`. It attaches to the running controller. On a native installation with only the Thread router running, `watch` starts a read-only controller. Stop it before starting the normal service.

A node identifies an accessory. An endpoint identifies a function on that accessory. Replace the example node numbers `21` and `22` with those from `nodes` and confirm the power endpoint with `read` before switching a real device.

| Command | Effect |
| --- | --- |
| `"$gw" watch 21` | Follow reports from one remote. |
| `"$gw" read 22` | Read the plug and identify its power endpoint. |
| `"$gw" refresh 22` | Retry discovery of the device’s endpoints. |
| `"$gw" power 22 1 on` | Switch on the plug at endpoint 1 and verify its state. |
| `"$gw" power 22 1 off` | Switch it off and verify its state. |

If a power command times out, check the result with `read` before retrying. MatterScout doesn’t automatically repeat an unconfirmed command.

[Write a rule](rules.md) · [Connect an agent](agents.md) · [Troubleshoot the gateway](operations.md#troubleshooting)
