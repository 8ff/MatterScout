# Rules

[MatterScout](../README.md) · [Dashboard](dashboard.md) · [Notifications](notifications.md) · [Agents](agents.md)

A rule connects one event to a power action, a notification or both. Rules run locally even when the dashboard is closed.

> When the entry door opens, turn on the entry light.

## Write a rule

[Pair and name](dashboard.md#pair-a-device) your devices. In **Rules → New rule**, select an event, then **Choose action**. Pick a light or plug to control, a [notification channel](notifications.md#write-a-notification-rule) or both. For motion lighting, set how long the area must stay clear before the light turns off.

Only events with a compatible action appear. If the list is empty, pair a supported light or plug, or enable **Rule actions** for a [notification destination](notifications.md#choose-what-to-send).

**Preview rule** checks the devices, actions and conflicts without switching power or sending a notification. **Save rule** enables a new rule for future events. Check [Events](dashboard.md#watch-events) to confirm what triggered it.

### JSON editor

To paste or customize a rule, open **New rule → Write JSON**. Copy the exact names from **Devices and examples**. **Check syntax** previews the result. **Save** checks the rule again before applying it.

This example assigns a remote button to an entry light.

```json
{
  "when": { "device": "Entry switch", "button": "ON", "event": "single_press" },
  "then": { "turn_on": "Entry light" }
}
```

To switch the light off with a second button, save a separate rule.

```json
{
  "when": { "device": "Entry switch", "button": "OFF", "event": "single_press" },
  "then": { "turn_off": "Entry light" }
}
```

Use the exact [button label](dashboard.md#name-devices-and-buttons) for `button`, such as `ON` or `Button 1`. The `event` specifies a single or double press. An optional top-level `name` of up to 80 characters adds a title above the dashboard summary.

## Events and actions

Copy the **full name** from **Devices and examples**. For example, `Desk relay · Output 2` identifies the output on endpoint 2. Devices with several outputs or sensors may also use suffixes such as `· Outlet 2`, `· Sensor 3` or `· Motion sensor 4`.

| Source | `when.event` | Available actions |
| --- | --- | --- |
| Button | `single_press`, `double_press` | `turn_on`, `turn_off` or a notification. |
| Recognized door or window contact | `opened`, `closed` | `turn_on`, `turn_off` or a notification. |
| Motion sensor | `motion_detected` | `turn_on` with `off_after_clear_seconds`, or a notification. |
| Motion sensor | `motion_cleared` | Notifications only. |
| Power state | `turned_on`, `turned_off` | Notifications only. |
| Other Boolean sensor | `became_true`, `became_false` | Notifications only. |

You can add a notification to any power action. Temperature, humidity, battery, illuminance and meter readings cannot trigger individual rules. For temperature and humidity alerts across all devices, use [notification settings](notifications.md#choose-what-to-send).

## Motion lighting

This rule turns the light on when the sensor detects motion and off after 90 seconds without motion.

```json
{
  "name": "Entry light with motion",
  "when": { "device": "Entry motion", "event": "motion_detected" },
  "then": { "turn_on": "Entry light", "off_after_clear_seconds": 90 }
}
```

**The timer starts when the sensor reports clear.** With a 30-second wait for that report and a 90-second timer, the final check comes two minutes after you leave. To test another detection, wait for the clear report in [Events](dashboard.md#watch-events) before walking past again.

- Set `off_after_clear_seconds` to a whole number from 0 to 86,400. Zero requests shutoff as soon as the gateway confirms all sensors are clear.
- New motion cancels the countdown. The full delay starts again when all linked sensors report clear. If several sensors control the light, the longest delay applies.
- Before switching off, the gateway reads every linked sensor again. It skips shutoff if any sensor reports motion or fails to respond.
- A power command for the same light from a button, door sensor or manual control cancels the countdown. A later motion cycle can start a new one.

![Motion lighting rule with a 90-second delay after the sensor reports clear](images/rules.png)

## Door and window rules

In **Devices and examples**, look for `opened` and `closed` on the contact you want to use. MatterScout recognizes each endpoint that reports both the [Matter Contact Sensor device type](https://csa-iot.org/wp-content/uploads/2024/05/matter-1-3-device-library-specification.pdf#page=63) (`0x0015`) and Boolean State.

If a paired sensor shows only `became_true` and `became_false`, choose **Details → Retry discovery** to refresh its device type. Older IKEA MYGGBETT pairings still work without this step. Generic Boolean events can only send notifications, even if you rename the device.

To switch a light on when the door opens and off when it closes, save these two rules separately. Check for warnings about existing motion rules.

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

**Door and motion rules act independently.** With these rules, closing the door switches the light off immediately, even during motion. New motion can turn it back on. The motion timer can also switch it off while the door stays open. Pause the motion rule to leave control to the door and buttons.

## Add a notification

Enable **Rule actions** for a [notification destination](notifications.md#choose-what-to-send). This rule sends a Slack message when the plug reports that it switched on.

```json
{
  "when": { "device": "Entry light", "event": "turned_on" },
  "then": { "notify": ["slack"], "message": "The entry light turned on." }
}
```

Set `notify` to `["script"]` or `["slack"]` for one destination and `["slack", "script"]` for both. Omit `message` for the default description or supply up to 240 plain-text characters. Keep webhooks and executable paths in **Settings**.

To announce a button press and switch a light with one rule, add `notify` to the button rule’s `then` object. This reports the press even if the plug fails to respond.

## Edit, pause or resolve a conflict

- **Edit rule** opens the saved JSON. **Check syntax** previews your changes. **Save** replaces the entire rule, including its name and notifications.
- **Edit with form** starts from the saved rule. Unsaved JSON edits won’t carry over. Use **Change event** to switch triggers, then **Preview rule** to review the result.
- **Save** preserves the enabled or paused status. Changing a motion sensor, target or delay cancels the previous countdown.
- **Pause** stops future actions and cancels affected timers. **Resume** waits for the next matching event. Neither switches power immediately.
- **Delete a rule** with **Edit rule → Remove rule → Confirm removal**.
- **Action already assigned.** Edit the existing rule. One event can control several outputs through separate rules, but each output and notification channel can appear only once per event. Paused rules still reserve those assignments.
- **Unknown or ambiguous name.** Copy the exact name from **Devices and examples**, including any room, number or endpoint suffix. Renaming a device or button preserves existing rules.
- **Name or rule changed during editing.** Nothing was saved. If the JSON draft is still visible, copy it. Reopen **Rules** and check the current names and assignments before trying again.

Initial reports and old button presses never trigger new actions. After a restart, the gateway can recover a recent countdown if the motion rules still match and fresh reports show the outlet on and all sensors clear. The full delay starts again. Losing the outlet connection cancels the countdown.

## Terminal commands

These examples use a **fictional** remote (node 21), plug (node 22) and motion sensor (node 23). Use `nodes` to find your node numbers and [`read` to check the endpoints](dashboard.md#terminal-controls).

For the managed gateway, run these commands while the service is running. For a native installation, work in the directory containing `state/`. Replace the first line with `gw="$HOME/.local/bin/matter-gw"` for a standalone binary or `gw=./target/release/matter-gw` for a source build.

```bash
gw="$HOME/.local/bin/matterscout"
"$gw" nodes
"$gw" rule list
"$gw" rule list --ids
"$gw" rule test 21 2
"$gw" rule test 21 2 --double
"$gw" rule test-motion 23 2
```

`rule list` shows enabled and paused rules using dashboard names. Add `--ids` for Matter node and endpoint numbers. Use `rule test` for a button press or `rule test-motion` for motion and clear events. Both preview enabled rules without switching power or sending notifications.

On a native installation, you can list and preview saved rules even while the controller is stopped.

The commands below **change saved rules**. Run only the command you need. For the full JSON format, including door rules and notifications, use the dashboard or an [MCP client](agents.md).

| Command | Effect |
| --- | --- |
| `"$gw" rule switch 21 22 1` | Set button 2 to turn outlet 1 on and button 1 to turn it off. Add `--reverse` to swap the buttons when creating the pair. |
| `"$gw" rule add 21 2 off 22 1 --double` | Turn the outlet off on a double press of button 2. |
| `"$gw" rule remove 21 2 off 22 1 --double` | Remove that exact double-press rule. |
| `"$gw" rule motion 23 2 22 1 --off-delay 90` | Link motion endpoint 2 to outlet 1 or update the existing delay to 90 seconds. |
| `"$gw" rule motion 23 2 22 1 --remove` | Remove that motion rule regardless of delay. |

Deleting a rule also removes its notifications. To keep a notification, edit the rule’s JSON instead. Make changes through the dashboard, CLI or agent tools. The gateway manages the versioned records in `~/.local/share/matterscout/state/rules.json` for a managed installation or `state/rules.json` for a native installation.
