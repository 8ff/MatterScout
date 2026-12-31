# Dashboard and devices

[MatterScout](../README.md) · [Rules](rules.md) · [Notifications](notifications.md) · [Agents](agents.md)

Use the dashboard to [pair a device](#pair-a-device), [watch events](#watch-events) or [inspect the Thread mesh](#read-the-thread-mesh). The gateway runs the rules, so closing the browser leaves your controls working. All pages work with JavaScript disabled.

## Before connecting a USB stick

[Start the dashboard](installation.md#try-the-dashboard) and open [http://127.0.0.1:5580/](http://127.0.0.1:5580/). **No USB stick detected** means this process cannot see a base SLZB-07. Choose **Try sample devices** to use a temporary home without signing in. The **Demo mode** banner stays visible while you work. Click **Press 1** or **Press 2** on the wall switch to try its rules. You can explore sample readings and the mesh, but the demo doesn't generate live sensor traffic. Stop the process with Ctrl+C to discard changes.

A configured gateway waiting for its stick shows a status page and retries automatically. Reconnect the original stick and check its [serial permissions](installation.md#prepare-the-usb-radio). Unplugging the radio clears temporary permissions. The page can be unavailable briefly while Thread starts. Refresh after a minute and sign in once the gateway is ready.

## Sign in

1. [Start the gateway](installation.md) and open the [local dashboard](http://127.0.0.1:5580/) on the same computer. For a separate Linux host, use the [SSH tunnel](operations.md#remote-dashboard-and-mcp).
2. On the gateway, run `~/.local/bin/matterscout login` as the user who installed it. For a native build, run `./matter-ai login` in the project directory instead.
3. Paste the one-time code and choose **Sign in**. Use the same hostname when you return.

Login works without Codex or a cloud account. Each code works once and expires after ten minutes or eight incorrect attempts. Run the command again to replace an unused code. The gateway ignores spaces, hyphens and letter case.

The browser stays signed in for up to 30 days, including across gateway restarts. Use **Settings → Access → Sign out** for this browser. To sign out every browser, run `~/.local/bin/matterscout auth logout` or, for a native build, `./matter-ai logout`. [Agent access](agents.md) is managed separately.

In **Settings → Appearance**, choose Amber, Dracula, Nord, Catppuccin Mocha or Solarized Light. The choice stays in that browser for up to a year. [Notifications](notifications.md) apply across the gateway.

## Supported devices

Look for **Matter over Thread** and **Bluetooth LE setup** in the product specifications. MatterScout uses Bluetooth for pairing and Thread for everyday control. It does not pair Zigbee or Matter-over-Wi-Fi devices.

Pairing requires a device certificate chain that matches one of the gateway's [production trust roots](../src/native/trust/README.md). The gateway uses a local snapshot without an online revocation check.

After pairing, check **Details** for readings and **Rules → Devices and examples** for usable events and actions. Support depends on the functions the accessory reports. A device can join Thread even if MatterScout cannot use any of its features yet. You can keep it paired and [request support](#request-support-for-a-device).

| Feature | What MatterScout can do |
| --- | --- |
| On/Off | Switch a light, relay or plug and verify the result. The endpoint must accept both On and Off. Dimming and color controls are unavailable. |
| Buttons | Use single and double presses on switches that support Matter's `MultiPressComplete` event and a press count of at least two. |
| Occupancy | Detect motion and start a [shutoff timer](rules.md#motion-lighting) when the sensor reports clear. |
| Boolean State | Show changes and send notifications. Only a [recognized contact](rules.md#door-and-window-rules) can switch power on open or close. |
| Temperature and humidity | Show live readings and changes in **Events**. |
| Battery, illuminance, power and energy | Use **Read now** to check available readings such as charge, voltage, lux, watts or imported energy. |

### Tested models

The following IKEA models have been tested with MatterScout. Each model links to its manual. For other devices, follow the manufacturer's instructions to open the Matter pairing window.

| Model | Open the Matter pairing window | What to check in MatterScout |
| --- | --- | --- |
| [BILRESA dual button](https://www.ikea.com/us/en/manuals/bilresa-remote-control-white-smart-dual-button__AA-2664471-1-100.pdf#page=4) | Press the system button once. | Check both buttons in **Events**. Single and double presses can control power. |
| [GRILLPLATS plug](https://www.ikea.com/us/es/manuals/grillplats-enchufe-inteligente__AA-2694229-1-2.pdf#page=4) | Plug it in or press the on/off button once. | Use **On** and **Off**. Choose **Read now** for power and energy measurements when available. |
| [MYGGBETT door/window sensor](https://www.ikea.com/us/en/manuals/myggbett-door-window-sensor-smart__AA-2664591-1-100.pdf#page=4) | Press the system button once. | Move the magnet away and back. Check for **Opened** and **Closed**. |
| [MYGGSPRAY motion sensor](https://www.ikea.com/us/en/manuals/myggspray-wireless-motion-sensor-smart__AA-2664594-1-100.pdf#page=4) | Press the system button once. | Check for motion and a later clear report. **Read now** can also show illuminance in lux. |
| [TIMMERFLOTTE temperature and humidity sensor](https://www.ikea.com/gb/en/manuals/timmerflotte-temperature-humidity-sensor-smart__AA-2662110-1-100.pdf#page=3) | Press the system button once. | Check temperature and relative humidity. |

## Pair a device

Bring one unpaired accessory close to the gateway computer's Bluetooth adapter. Open the Matter pairing window using the device manual or the [tested models](#tested-models) table. Keep setup numbers, QR text and photos private.

1. Open **Add device**. Choose one input method from the table below.
2. Keep the accessory nearby. The progress page updates every two seconds as MatterScout connects over Bluetooth, verifies the device, adds it to Thread and discovers its controls. Allow several minutes. You can leave and return to **Add device** while pairing continues.
3. Select **Name this device** or **Open device**. Check its available controls and readings. New devices start with no rules assigned.

| What you have | What to enter |
| --- | --- |
| Manual code | Type the 11 or 21 digits, including leading zeros. Spaces and hyphens are optional. Select **Start pairing**. |
| Decoded QR text | Paste the entire `MT:` string with all punctuation. Select **Start pairing**. |
| QR photo | Expand **Pair from a QR photo**, choose a JPEG or PNG and select **Pair from photo**. |

Use a single clear QR code with the **Matter logo** and a white margin. The photo limit is 8 MiB, 25 megapixels and 8,192 pixels per side. The gateway decodes the photo locally and discards it.

The dashboard shows the code as you type. For hidden input, run `~/.local/bin/matterscout pair --hidden` or, for a native build, `./target/release/matter-gw pair --hidden`. Omit `--hidden` for visible input. The terminal and browser share one pairing slot.

### If pairing stops

For a device that offers both Wi-Fi and Thread, select Thread on the device before pairing. Check **Devices** before starting over. A pending entry means the gateway reserved a node number. If it could not confirm pairing, wait at least 4 minutes and 5 seconds from the reservation. Wake the accessory and choose **Details → Retry discovery**.

## Name devices and buttons

On **Devices**, open **Details → Name and room**. Choose a name that describes what the device controls, such as `Entry light` for a plug powering a lamp. Add a room if useful. Leave the name empty to restore the product name.

For a remote, open the **Events** link under **Button names**. Press each button separately and note the reported number. Give each a distinct label such as `ON` or `OFF`, then choose **Save changes**. Leave a field empty to use the numbered label, such as `Button 1`.

The gateway stores names locally. [Authorized agents](agents.md#choose-a-connection) can read them and [notifications](notifications.md) can include them. The limits are 64 characters for a display name, 48 for a room and 32 for a button. Renaming a device or button updates existing rule descriptions without changing their behavior. Assign actions in [Rules](rules.md).

## Switch a light, plug or relay

On **Devices**, find the accessory and check the current **Power** value. If it has multiple outputs, select the right endpoint. Choose **On** or **Off**. The gateway reads back the state before showing **Power change confirmed**. If the result is uncertain, check **Details → Read now** before retrying.

If you see **Controls unavailable**, wait for the device's power report to arrive. Open **Details** to check the subscriptions. A device recovering from a power loss may take time to rejoin Thread.

## Watch events

Open **Events** and filter by device to identify a button or check a sensor. To test a rule that turns a light on, start with the light off. Switch to **All devices** so you can see both the triggering event and the light's power report.

- **Events** refreshes every three seconds. The gateway keeps the latest 64 changes across all devices in memory. Restarting clears that list. A connected remote may show **No press yet**.
- **Devices** refreshes every 12 seconds and includes up to eight recent changes. Select **Pause refresh** to hold a page still, then resume with the play icon. The gateway keeps processing reports while the page is paused.
- **Details → Read now** asks the accessory for its current values. The separate **Direct reading** section shows the age of that snapshot. Battery and meter data appear when available. Sleeping devices may take up to a minute to reply.

## Understand device status

A subscription is a stream of reports about one function. A remote can report each button separately. The online count excludes the USB gateway and devices with no supported live reports.

| Status | What it means |
| --- | --- |
| **Online** | All supported subscriptions are active. |
| **Partial** | Some reports are missing. Open **Details** to see which ones are active. |
| **Offline** | The device supports live reports but none are active. It may still be reconnecting. |
| **Paired** | Pairing succeeded. MatterScout has no live reports to check connectivity. Look for **Read now** for measurements available on request, such as battery level. If **Read now** is absent, there are no supported readings yet. |
| **Pending** | Setup is incomplete. Wake the device and [retry discovery](#if-pairing-stops). |

## Request support for a device

If a paired device is missing a control, reading or rule event, sign in and open **Devices → Details → Preview support report**. Keep the device nearby and awake so it can reply. The preview is read-only. It does not change settings or add controls.

**Used by MatterScout** lists common features that supply readings, controls or events. **Also advertised** lists other common features discovered on the device. For example, a light can offer level control even when MatterScout can only switch it on and off. The full report also includes IDs for features without a known name.

[![A fictional device report showing the difference between On/off and Level control](images/support.png)](images/support.png)

Review the JSON before sharing it. The report describes the model and its capabilities using numeric identifiers. It leaves out names, unique device identifiers, setup codes and live readings. **Download JSON** saves `matterscout-device-report.json` locally. MatterScout never uploads the report.

To share it, open a [**Device support request**](../CONTRIBUTING.md#request-device-support) in the project's GitHub repository. Describe the missing feature. Attaching a reviewed report is optional, and even a **Partial report** can help. GitHub issues are public. GitHub uploads attachments as soon as you select them. If pairing failed or the device cannot respond, you can still file an issue with the model name and a public product link. Keep QR labels and setup codes private.

## Read the Thread mesh

![Example map with two routers and a remote that changed parents](images/mesh.png)

Open **Thread mesh** to see which radios can hear each other. A plug may relay traffic for one sensor while another talks directly to the gateway. The spacing is schematic. Select a named device to see its details.

| What you see | How to read it |
| --- | --- |
| Solid line | A link between routers. |
| Dashed line | An end device and its current parent router. |
| Link quality | 1 to 3, with 3 strongest. In and out refer to the router in **Connection**. Bars show the weaker direction when both are available. |
| RSSI | Signal strength at the receiver. A reading of −55 dBm is stronger than −75 dBm. |
| Age | Time since the receiver last heard its neighbor at the moment of measurement. A dash means the reading is missing. |
| Location unknown | The survey could not match this paired device to a single radio. Check **Devices** for its report status. |

A survey may show routers before sleeping sensors respond. The page checks for progress every three seconds and keeps the previous map visible during a refresh.

- **Refresh** reuses a survey across tabs for 30 seconds unless the device list changes.
- **Start live** checks again 60 seconds after each survey finishes.
- **Pause live** or leave the page to stop updates in that tab.

The timestamp marks the survey start in UTC. When a known device changes parents, the next survey names both parents below the diagram. Thread router numbers can change. Use the **#** Matter node number for terminal commands.

## Terminal controls

Use the account that installed MatterScout. With the packaged gateway running, these commands work from any directory. For a native build, start in the project directory and set `gw=./target/release/matter-gw` in place of the first line.

```bash
gw="$HOME/.local/bin/matterscout"
"$gw" status
"$gw" nodes
"$gw" watch
```

Use Ctrl+C to exit `watch`. It attaches to a running controller. On a native installation with just the Thread router running, `watch` starts a read-only controller. Stop it before starting the normal service.

The following examples use **fictional** node numbers. Replace `21` with your remote and `22` with your plug from `nodes`. A node identifies an accessory. An endpoint identifies a function on that accessory.

| Command | Effect |
| --- | --- |
| `"$gw" watch 21` | Follow reports from one remote. |
| `"$gw" read 22` | Read the plug and identify its power endpoint. |
| `"$gw" refresh 22` | Retry discovery of the device's endpoints. |
| `"$gw" power 22 1 on` | Switch on the plug at endpoint 1 and verify its state. |
| `"$gw" power 22 1 off` | Switch it off and verify its state. |

The last two commands switch real hardware. Confirm the node and endpoint first. If a command times out, use `read` to check the result. The controller avoids automatically repeating an unconfirmed power command.

Next, [write a rule](rules.md), [connect an agent](agents.md) or [troubleshoot the gateway](operations.md#troubleshooting).
