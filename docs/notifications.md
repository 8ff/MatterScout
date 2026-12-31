# Send notifications

[MatterScout](../README.md) · [Dashboard](dashboard.md) · [Rules](rules.md) · [Agents](agents.md)

MatterScout can post to one Slack channel and run one local program.
Both are off by default. [Sign in](dashboard.md#sign-in) to the installed
gateway and configure each destination under **Settings → Notifications**.

## Choose what to send

| Scope | Destination filters |
| --- | --- |
| A specific device or button | **Rule actions** plus a [notification rule](#write-a-notification-rule) |
| Every device | Event types such as **Device offline** or **Power change** |
| Every device, with a custom message for one trigger | Both **Rule actions** and the relevant event type |

Each destination gets at most one message per event. An enabled rule takes
priority over a matching gateway-wide filter. Pausing the rule leaves that
filter active. The first reading on a subscription establishes a baseline
without announcing a change.

**Temperature** and **Humidity** apply to all devices and can generate
frequent messages. Rules do not support temperature or humidity thresholds.

## Connect Slack

Create an [incoming webhook](https://docs.slack.dev/messaging/sending-messages-using-incoming-webhooks/)
for the target channel. **Keep the URL secret.** Never put it in rules,
issues, screenshots or chat. The gateway needs DNS and direct outbound HTTPS
to `hooks.slack.com` or `hooks.slack-gov.com`. It ignores proxies and
rejects redirects.

Save the URL and filters under **Slack**. **Send test** posts a real message
to the saved channel. Saving alone sends nothing. Device alerts include the
device name and message as plain text.

The dashboard hides the saved URL. Leave it blank on later edits to keep the
webhook. Replacing it redirects all Slack notifications, including existing
rules.

## Install a local handler

The [gateway](installation.md) creates `state/scripts/` on first start.
Install **only trusted code** here. A handler runs with the gateway’s
permissions and can read its private data. Any signed-in dashboard user can
select and test an eligible executable in this directory.

### Managed installation

Handlers run **inside the container**. The host directory
`~/.local/share/matterscout/state/scripts/` appears as `/work/state/scripts/`.
Use the filename or the absolute **container** path in Settings. The image
includes `/bin/sh` and Bash. It has no Python interpreter or access to
arbitrary host programs.

Run this example on the host as the installing user. It requires both
filenames to be unused. **Every delivery, including a test, overwrites
`latest-event.json`.** Keep that file private and out of source control.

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

Save `notify.sh` under **Local script** with the desired filters. **Run test**
should write a `test` event to `latest-event.json`. Real events can include
private device names and messages.

### Native installation

Native handlers run on the host. From the gateway’s working directory, use
the shell example with `cd state/scripts` or, if `/usr/bin/python3` is
available, save the following as a new `state/scripts/notify.py`. It validates
the payload without storing or forwarding it. Add delivery logic after the
checks to handle real events.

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

Restrict the directory and file to the gateway user.

```sh
chmod 0700 state/scripts state/scripts/notify.py
```

Save `notify.py` under **Local script**. For this example, **Delivery confirmed**
means the script accepted the test payload.

### How the handler runs

- Use a regular executable directly in `state/scripts/`. The gateway user
  must own the directory and file. Use mode `0700` for both and a shebang
  for scripts. Filenames must match `[A-Za-z0-9][A-Za-z0-9._-]*`. Symlinks,
  hard-linked files, nested executables and command arguments are rejected.
- MatterScout runs the file directly, with no arguments, in the scripts
  directory. The only environment variable supplied is `PATH=/usr/bin:/bin`.
  The handler shares the router’s network namespace.
- Read one UTF-8 JSON line from standard input, up to 3,072 bytes before
  the newline. Treat names and messages as untrusted data. Quote shell
  expansions, use a fixed `printf` format and never pass the payload to
  `eval` or `sh -c`.
- Wait for helpers and exit with status 0 within five seconds. MatterScout
  discards standard output and standard error and terminates any remaining
  processes in the handler’s process group. Success confirms only what
  the script checked.

### Payload

A power change on a fictional light produces a line like this.

```json
{"event":"power","timestamp_ms":1767000000000,"message":"Entry light · Power on","node":"22","endpoint":1,"device":"Entry light","value":true}
```

`timestamp_ms` is Unix time in milliseconds. The node ID is a decimal string.
Device events include a display name and a message prefixed with that name.
Rule notifications also include `rule_id`. Connectivity events omit `endpoint`.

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

Script events can differ from [rule triggers](rules.md#door-and-window-rules).
A recognized contact offers `opened` and `closed` in rules. The handler
receives `boolean` for both. Use `node` and `endpoint` together to distinguish
contacts on one device.

## Write a notification rule

Enable **Rule actions** for each destination. In the [rule editor](rules.md#write-a-rule), choose an event and select the channels under **Notify via**. A rule can send a notification and switch power on the same event.

This rule sends a Slack message on a double press of **Chime**.

```json
{
  "name": "Workshop chime",
  "when": { "device": "Workshop switch", "button": "Chime", "event": "double_press" },
  "then": { "notify": ["slack"], "message": "Someone is at the workshop." }
}
```

This [motion rule](rules.md#motion-lighting) turns on a light and sends the
detection event to both destinations. The 90-second shutoff timer starts
when the sensor reports clear.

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

The alert describes the **trigger** even if power control fails. To report
the actual state change, use a separate rule on **Hall light** with `turned_on`
or `turned_off`. To announce that the sensor cleared, use `motion_cleared`
on **Hall sensor**.

The optional plain-text `message` accepts up to 240 characters. Omit it to
use the default description. Each trigger can use a given destination in
only one rule, including paused rules. [Agents](agents.md) can select only
destinations enabled for **Rule actions**.

## Delivery and troubleshooting

**Settings** shows the last outcome and counts of pending or skipped
messages. Each destination has its own in-memory queue of 16 waiting
messages. Slack attempts are at least one second apart. MatterScout tries
once per message and can skip delivery if the queue fills, the rule changes
or the wait exceeds 30 seconds. Restarting clears both queues. Use a
dedicated alarm system for safety-critical alerts.

| Symptom | What to check |
| --- | --- |
| No notification | Confirm the destination is enabled and the rule or event filter matches. Trigger a fresh change after the initial subscription. |
| Test is busy | Wait for pending deliveries to finish, then test the saved destination. |
| Slack rejects the test | Verify the webhook and channel. If Slack is rate-limiting requests, allow time before trying again. |
| Script fails | Check ownership, directory and file modes, the full path, interpreter and exit code. A managed handler needs an interpreter available inside the container. |
| Settings unavailable | Check the gateway log and permissions on `state/settings.json`, then restart after repair. Invalid notification settings disable delivery while local control continues. |

Pausing, changing or removing a destination discards its queue. An
in-progress delivery can finish. **Remove** also clears the saved
destination. Existing rules can send again when you resume or replace it.
Power actions still run when notifications are unavailable.

Keep `state/settings.json` private (mode `0600`). An
[encrypted `.tar.age` backup](operations.md#back-up-the-gateway) includes
the Slack webhook, filters, pause settings and the entire `state/scripts/`
tree, including any event files. It also carries device pairings, rules,
timer records and browser and agent access. Protect the backup and store
its passphrase separately.

When [moving the gateway](operations.md#move-to-another-linux-host), restore
only a trusted backup. Offline import adjusts the saved absolute handler
path to the destination’s scripts directory without running the handler.
Check its interpreter and dependencies before startup. Enabled handlers
can run on the next matching event.
