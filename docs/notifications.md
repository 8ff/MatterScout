# Send notifications

[MatterScout](../README.md) · [Dashboard](dashboard.md) · [Rules](rules.md) · [Agents](agents.md)

MatterScout can post to one Slack channel and run one local program. Both destinations are off by default. Sign in to the [dashboard](dashboard.md) using `~/.local/bin/matterscout login` for the packaged gateway or `./matter-ai login` for a native build. Configure each destination under **Settings → Notifications**. The choices apply to the entire gateway.

## Choose what to send

| Goal | Select under **Notify me about** |
| --- | --- |
| One device or button, with your own message | **Rule actions**, then create a [notification rule](#write-a-notification-rule) |
| Every event of a type across all devices | One or more event types, such as **Device offline** or **Power change** |
| A general filter with a custom message for a particular event | Both **Rule actions** and the relevant event type |

Each destination receives at most one message per event. An enabled rule takes priority over a matching general filter. Pausing that rule leaves the general filter active. The first reading of a subscription establishes a baseline, so startup won’t send a stream of state changes.

**Temperature** and **Humidity** can produce frequent messages. These filters work across the gateway. Individual temperature or humidity thresholds aren’t available as rule triggers.

## Connect Slack

1. Follow [Slack’s incoming webhook guide](https://docs.slack.dev/messaging/sending-messages-using-incoming-webhooks/) to create a webhook for the desired channel. Treat the URL as a secret. Keep it out of issues, screenshots, chat and rules.
2. Paste the URL into **Slack → Incoming webhook URL**. The gateway accepts HTTPS incoming webhooks on `hooks.slack.com` and `hooks.slack-gov.com`. Choose the events you want and select **Save and enable**.
3. Select **Send test** to post one real message. Verify it in the intended channel. Saving alone sends no test.

Slack receives the device name and message as plain text. The gateway needs direct outbound HTTPS and DNS for this destination. On later edits, leave the URL blank to keep the saved webhook. Replacing it redirects all Slack notifications, including those from existing rules.

## Install a local handler

Start the [gateway](installation.md) once to create its scripts directory. Install only code you trust. A handler runs with the gateway’s permissions and can access its private data. A signed-in dashboard user can select and test any valid executable in this directory.

### Packaged installation

Handlers run **inside the container**. Place the file on the host in `~/.local/share/matterscout/state/scripts/`. The container sees this directory as `/work/state/scripts/`. Enter just the filename in Settings. If you use an absolute path, use the container path.

The image includes `/bin/sh` and Bash. It has no Python interpreter or automatic access to programs and files elsewhere on the host.

This example keeps the latest event in a private `latest-event.json` file next to the handler. **Each delivery replaces that file**, including tests. Use the example only if both filenames are unused. Run this block on the host as the user who installed MatterScout.

```sh
(
  set -euC
  umask 077
  cd "$HOME/.local/share/matterscout/state/scripts"
  for file in notify.sh latest-event.json
  do
    if [ -e "$file" ] || [ -L "$file" ]
    then
      echo "$file already exists" >&2
      exit 1
    fi
  done
  cat > notify.sh <<'HANDLER'
#!/bin/sh
set -eu
umask 077
IFS= read -r payload
printf '%s\n' "$payload" > latest-event.json
HANDLER
  chmod 0700 notify.sh
)
```

In **Local script → Executable path**, enter `notify.sh`. Select **Rule actions** and choose **Save and enable**, then **Run test**. Look for **Delivery confirmed** and check that `latest-event.json` contains an event named `test`. Real events can include private device names and messages. Keep that file out of source control.

### Native installation

When you run the controller directly on the host, the scripts directory is `state/scripts/` in the project directory. The shell example also works here if you change its `cd` line to `cd state/scripts` and start from the project directory.

If `/usr/bin/python3` is installed on that host, you can use this Python example instead. Save it as `state/scripts/notify.py` if the filename is unused. It validates the input without writing event data to disk or contacting another service. Add your own delivery logic after the checks.

```python
#!/usr/bin/python3
import json
import sys

alert = json.load(sys.stdin.buffer)
if not isinstance(alert, dict):
    raise SystemExit(1)
if not all(isinstance(alert.get(key), str) for key in ("event", "message")):
    raise SystemExit(1)
if alert["event"] == "test":
    raise SystemExit(0)
```

From the project directory, give only the owner access to the directory and file.

```sh
chmod 0700 state/scripts state/scripts/notify.py
```

Enter `notify.py` in **Local script → Executable path**. Choose the event filters and select **Save and enable**, then **Run test**. With this example, **Delivery confirmed** means the script accepted the test payload.

### How the handler runs

- Place a regular executable directly in the scripts directory. The gateway user must own both. Use mode `0700` for both and include a shebang for scripts. Start the filename with an ASCII letter or digit and use only ASCII letters, digits, dots, underscores and hyphens. The gateway rejects symbolic links, hard-linked executables, subdirectories and shell arguments.
- The gateway runs the saved executable directly with no arguments. It sets the working directory to the scripts directory and supplies only `PATH=/usr/bin:/bin` in the environment. The handler shares the router’s network namespace.
- Read one UTF-8 JSON line from standard input. The payload limit is 3,072 bytes before the newline. Treat names and messages as untrusted data. Keep shell expansions quoted, use a fixed `printf` format and never feed the payload to `eval` or `sh -c`.
- Exit with status 0 within five seconds. Wait for any helpers before exiting. The gateway discards standard output and standard error and ends remaining processes in the handler’s process group. A successful exit confirms only what your script checked.
- MatterScout saves the absolute script path. After [moving the gateway](operations.md#move-to-another-linux-host), check the handler, path and permissions before testing again.

### Payload

A power change can produce the following line with fictional device details.

```json
{"event":"power","timestamp_ms":1767000000000,"message":"Entry light · Power on","node":"22","endpoint":1,"device":"Entry light","value":true}
```

`timestamp_ms` is Unix time in milliseconds. The node ID is a decimal string. Device events include a display name and a message prefixed with that name. When a rule supplies the notification, the payload also includes its `rule_id`. Connectivity events omit `endpoint`.

| `event` | `value` |
| --- | --- |
| `button` | Number of presses |
| `motion`, `clear` | `true` for detected, `false` for clear |
| `power` | `true` for on, `false` for off |
| `boolean` | Raw Boolean State. On a recognized contact, `false` means open and `true` means closed. Check the device before interpreting other Boolean reports. |
| `temperature` | Degrees Celsius or `null` if unavailable |
| `humidity` | Relative humidity in percent or `null` if unavailable |
| `offline`, `online` | `false` after the last subscription drops, `true` when a known disconnect recovers |
| `test` | Only `event`, `timestamp_ms` and `message` are present |

These are script event names. For a rule, copy the trigger from **Rules → Devices and examples**. A recognized contact offers `opened` and `closed` as [rule events](rules.md#door-and-window-rules) while the script receives `boolean` for both. Use `node` and `endpoint` together to distinguish multiple contacts on one device.

## Write a notification rule

Enable **Rule actions** on each destination you want to use. In **Rules → New rule**, replace the example names with exact names from your devices. Choose **Check syntax**, review the result, then **Save**. To add a notification to an existing power action, choose **Edit JSON** on that rule.

This example sends a Slack message when the **Chime** button is double-pressed.

```json
{
  "name": "Workshop chime",
  "when": { "device": "Workshop switch", "button": "Chime", "event": "double_press" },
  "then": { "notify": ["slack"], "message": "Someone is at the workshop." }
}
```

This [motion rule](rules.md#motion-lighting) turns on a light and sends the detection event to both destinations. The 90-second shutoff timer starts when the sensor reports clear.

```json
{
  "when": { "device": "Hall sensor", "event": "motion_detected" },
  "then": {
    "turn_on": "Hall light",
    "off_after_clear_seconds": 90,
    "notify": ["slack", "script"],
    "message": "Motion detected."
  }
}
```

The message describes the **trigger** even if power control fails. To report the light’s actual state change, use a separate notification rule on **Hall light** with `turned_on` or `turned_off`. To announce that the sensor cleared, use `motion_cleared` on **Hall sensor**.

The optional plain-text message can contain up to 240 characters. Omit `message` to use the default description. A given trigger can use each destination in only one rule, including paused rules. An [agent](agents.md) can select only channels enabled for **Rule actions**.

## Delivery and troubleshooting

Reload **Settings** for the last outcome and any pending or skipped messages. Slack and scripts have separate in-memory queues of 16 waiting messages each. Slack attempts are spaced at least one second apart. The gateway attempts delivery once. It can skip messages when a queue fills, a rule changes or the event waits more than 30 seconds. Restarting clears the queues. Use a dedicated alarm system for safety-critical alerts.

| Symptom | What to check |
| --- | --- |
| No notification | Confirm the destination is enabled and the rule or event filter matches. Trigger a fresh change after the initial subscription. |
| Test is busy | Wait for pending deliveries to finish, then test the saved destination. |
| Slack rejects the test | Verify the webhook and channel. If Slack is rate-limiting requests, allow time before trying again. |
| Script fails | Check ownership, directory and file modes, the full path, interpreter and exit code. A packaged handler needs an interpreter available inside the container. |
| Settings unavailable | Check the gateway log and permissions on `state/settings.json`, then restart after repair. Invalid notification settings disable delivery while local control continues. |

**Pause** discards waiting messages for that destination. **Resume** enables future deliveries. Saving a changed destination also discards its queue. **Remove** clears the saved destination after confirmation. An in-progress delivery can finish. Power actions still run when notifications are unavailable. Existing rules may start sending again when you re-enable or replace a destination.

The packaged installation stores `state/` under `~/.local/share/matterscout/`. A native installation uses the project directory. Keep `state/settings.json` private (mode `0600`). It stores filters, the absolute script path and the Slack webhook. The dashboard never shows a saved webhook again. The [standard backup](operations.md#back-up-the-gateway) excludes these settings and handlers. Keep separate protected copies of `state/settings.json` and any scripts you want to restore.
