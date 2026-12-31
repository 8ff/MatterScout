# Rules

[MatterScout](../README.md) · [Dashboard](dashboard.md) · [Notifications](notifications.md) · [Agents](agents.md)

A rule connects one device event to a power action, a notification or both. MatterScout runs it locally, even when the browser is closed. The dashboard shows a sentence for every saved rule.

> Press ON once on Entry switch → Turn on Entry light

Jump to [motion lighting](#motion-lighting), [door and window rules](#door-and-window-rules), [notifications](#add-a-notification) or [terminal commands](#terminal-commands).

## Write a rule

[Pair and name](dashboard.md#pair-a-device) your devices. In **Rules → Devices and examples**, check which events and actions each device offers. A reading can appear on the dashboard without being available as a trigger.

This example uses a remote and a plug with fictional names. For a sensor and plug, start with the [motion](#motion-lighting) or [door](#door-and-window-rules) example.

1. Open **New rule** and paste the example below. You can also start with **Devices and examples → Example rules**.
2. In **Devices and examples**, expand your remote. Copy its complete button event into `when`. Expand your plug and copy its `turn_on` action into `then`. Keep the exact names from the gateway.
3. Choose **Check syntax**. Read the preview and any warnings. The gateway checks JSON, names, supported actions and conflicts without saving, operating devices or sending notifications.
4. Choose **Save** to check again and enable the rule for future events. With the plug off, press the button. Check **Events → All devices** for the press and the plug's power report.

```json
{
  "when": { "device": "Entry switch", "button": "ON", "event": "single_press" },
  "then": { "turn_on": "Entry light" }
}
```

If your remote has a second button, you can use it to switch the light off with a separate rule.

```json
{
  "when": { "device": "Entry switch", "button": "OFF", "event": "single_press" },
  "then": { "turn_off": "Entry light" }
}
```

The `button` value is the [button label](dashboard.md#name-devices-and-buttons), such as `ON` or `Button 1`. The `event` describes the press. An optional top-level `name` of up to 80 characters gives the rule a title. The dashboard still shows what it does.

## Events and actions

Copy the **full name** shown under **Devices and examples**. A device with several controllable outputs can expose names such as `Desk relay · Output 2`. A recognized plug may use `· Outlet 2`. Multiple sensors on one device can have suffixes such as `· Sensor 3` or `· Motion sensor 4`. Each number identifies an endpoint on that device.

| Source | `when.event` | Available actions |
| --- | --- | --- |
| Button | `single_press`, `double_press` | Use the exact `button` label. Choose `turn_on`, `turn_off` or a notification. |
| Recognized door or window contact | `opened`, `closed` | Choose `turn_on`, `turn_off` or a notification. |
| Motion sensor | `motion_detected` | Use `turn_on` with `off_after_clear_seconds`, or send a notification. |
| Motion sensor | `motion_cleared` | Notifications only. |
| Power state | `turned_on`, `turned_off` | Notifications only. |
| Other Boolean sensor | `became_true`, `became_false` | Notifications only. |

Every power action can also send a notification. Temperature, humidity, battery, illuminance and meter readings cannot trigger individual rules. [Notification settings](notifications.md#choose-what-to-send) include gateway-wide event filters for temperature and humidity changes.

## Motion lighting

This rule turns the light on when a sensor detects motion and waits 90 seconds after the sensor reports clear before switching off.

```json
{
  "name": "Entry light with motion",
  "when": { "device": "Entry motion", "event": "motion_detected" },
  "then": { "turn_on": "Entry light", "off_after_clear_seconds": 90 }
}
```

**The clock starts at the clear report.** A sensor may stay occupied for a while after movement stops. Walking past again during that time may produce no new event. To test a second detection, watch for clear in [Events](dashboard.md#watch-events) first.

- Set `off_after_clear_seconds` to a whole number from 0 to 86,400. Zero requests shutoff as soon as clear is confirmed.
- New motion cancels the countdown. The next clear transition starts a full interval. If several sensors control the same light, all must stay clear for the longest configured delay.
- The gateway reads the linked sensors again before switching off. If it cannot confirm that every sensor is clear, it skips the shutoff.
- A button action, a door action or a manual gateway power command for that light cancels its pending countdown. A later motion cycle can start a new one.

For example, if the sensor reports clear 30 seconds after you leave, the 90-second countdown reaches its final check two minutes after you left.

![Check syntax previews a 90-second motion timer before saving](images/rules.png)

## Door and window rules

Look for `opened` and `closed` under **Devices and examples**. MatterScout recognizes each endpoint that reports both the [Matter Contact Sensor device type](https://csa-iot.org/wp-content/uploads/2024/05/matter-1-3-device-library-specification.pdf#page=63) (`0x0015`) and Boolean State. If a device has multiple contacts, choose the event from the specific sensor you want to use.

If a previously paired sensor shows only `became_true` and `became_false`, choose **Details → Retry discovery** to refresh its device type. Older saved IKEA MYGGBETT pairings still work without this step. Generic Boolean events can send notifications only. Renaming the device cannot change its capabilities.

To turn a light on when the door opens and off when it closes, save each of the following objects separately. Check for warnings about existing motion rules.

```json
{
  "when": { "device": "Entry door", "event": "opened" },
  "then": { "turn_on": "Entry light" }
}
```

```json
{
  "when": { "device": "Entry door", "event": "closed" },
  "then": { "turn_off": "Entry light" }
}
```

**Door and motion rules act independently.** Closing the door switches off the light immediately, even during motion. New motion can turn it back on. The motion timer can turn it off while the door stays open. Pause the motion rule if you want only the door and buttons to control the light.

## Add a notification

Enable **Rule actions** for a [notification destination](notifications.md#choose-what-to-send) first. To send a message only when the plug reports that it switched on, use its `turned_on` event.

```json
{
  "when": { "device": "Entry light", "event": "turned_on" },
  "then": { "notify": ["slack"], "message": "The entry light turned on." }
}
```

Choose one destination with `["script"]` or `["slack"]`. Use `["slack", "script"]` for both. Omit `message` for the default description or supply up to 240 plain-text characters. Keep webhooks and executable paths in **Settings**.

To announce a button press and switch a light with one rule, add `notify` to that button rule's `then` object. The notification describes the press, even if the plug fails to respond.

## Edit, pause or resolve a conflict

- **Edit JSON** opens the complete saved definition. Keep any fields you want to preserve. Saving an edit preserves the rule's enabled or paused status. A change to a motion sensor, target or delay cancels the previous countdown.
- **Pause** stops future actions and cancels affected timers. **Resume** waits for a new event. Neither changes the light immediately. To delete a rule, choose **Edit JSON → Remove rule → Confirm removal**.
- **If an action is already assigned**, edit the existing rule. One event can control multiple outputs through separate rules. Each event and output pair can appear only once. The same limit applies per event and notification channel. Paused rules still reserve those combinations.
- **If a name is unknown or ambiguous**, copy the exact name from **Devices and examples**, including any room, number or endpoint suffix. A saved rule follows the original device and button through a rename.
- **If a name or rule changes while the editor is open**, copy your edits, reload **Rules** and review the current names and rule before saving again. This protects against applying an old draft to a different device.

Initial reports and old button presses never trigger new actions. After a restart, the gateway can recover a recent countdown if the motion rules still match and fresh reports show the outlet on and all sensors clear. The full delay starts again. Losing the outlet connection cancels the countdown.

## Terminal commands

With the packaged gateway running, use `~/.local/bin/matterscout nodes` to find your devices. The examples use a **fictional** remote at node 21, plug at node 22 and motion sensor at node 23. Substitute your own [node and endpoint numbers](dashboard.md#terminal-controls).

```bash
gw="$HOME/.local/bin/matterscout"
"$gw" nodes
"$gw" rule list
"$gw" rule list --ids
"$gw" rule test 21 2
"$gw" rule test 21 2 --double
"$gw" rule test-motion 23 2
```

`list` prints the same descriptions as the dashboard. `--ids` shows the underlying Matter numbers. `test` and `test-motion` preview enabled rules without switching power or sending notifications.

For a native build, run the same commands from the project directory with `gw=./target/release/matter-gw`. In that setup, listing and previewing rules also work from saved data while the controller is stopped.

The commands below **change the saved rules**. Choose only the command you need. For the full JSON format, including door rules and notifications, use the dashboard or an [MCP client](agents.md).

| Command | Effect |
| --- | --- |
| `"$gw" rule switch 21 22 1` | Assign button 2 to on and button 1 to off for outlet 1. Add `--reverse` to swap these when creating the pair. |
| `"$gw" rule add 21 2 off 22 1 --double` | Turn the outlet off on a double press of button 2. |
| `"$gw" rule remove 21 2 off 22 1 --double` | Remove that exact double-press rule. |
| `"$gw" rule motion 23 2 22 1 --off-delay 90` | Link motion endpoint 2 to outlet 1 or update the existing delay. |
| `"$gw" rule motion 23 2 22 1 --remove` | Remove that motion rule regardless of delay. |

Removing a rule also removes any notification attached to it. To keep the notification, edit the JSON instead. Use the dashboard, CLI or agent tools for changes. The gateway manages its own versioned records in `~/.local/share/matterscout/state/rules.json` for the packaged installation or `state/rules.json` for a native build.
