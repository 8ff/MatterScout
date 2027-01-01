# Inside MatterScout

[MatterScout](../README.md) runs one Rust controller for a Matter fabric,
a group of devices with a common root of trust. The controller receives
reports, applies rules and verifies device state. That work continues when
browsers and agents disconnect.

![Packaged MatterScout. The dashboard, MCP and CLI reach one Rust controller that shares a rootless Podman container with the OpenThread Border Router. The host provides storage, a USB Thread radio and Bluetooth LE for pairing.](images/architecture.svg)

## Where the processes run

Both [installation modes](installation.md) use the same controller and
OpenThread Border Router (OTBR). OTBR owns the base SMLIGHT SLZB-07 USB
radio. The controller uses the host’s Bluetooth LE adapter for pairing.

| Component | Managed (`.run` or `./install.sh`) | Native (standalone binary or source build) |
| --- | --- | --- |
| systemd user service | [`matterscout.service`](../deploy/matterscout.service) | [`matter-gw.service`](../deploy/matter-gw.service) for a source build |
| Controller | Inside the rootless `matterscout` container with OTBR | Host process that [joins the router’s network namespace](../src/stack.rs) |
| Published ports | Dashboard (default `5580`) and local HTTP MCP on `5580` | Same plus loopback-only `8081` for OTBR |
| Persistent state on the host | `~/.local/share/matterscout/state/` | `state/` in the gateway’s working directory |

For a managed gateway, systemd runs the [host launcher](../deploy/matterscout)
at `~/.local/bin/matterscout`. The launcher starts the pinned
[image](../Containerfile) with a filtered D-Bus proxy to BlueZ at
`/host/bluez`. The container has no Podman socket or direct access to
the host’s system or user bus.

Inside the container, [`/usr/local/bin/matterscout`](../deploy/image-cli)
drops Linux capabilities before running the Rust binary. Its container UID 0
maps to the installing user’s unprivileged host UID. OTBR retains the network
capabilities it needs inside the container.

The managed [OTBR REST API](../src/router.rs) listens on `127.0.0.1:8081`
inside the container. **Native mode also exposes this port on host
loopback.** Keep it private. The API can return the Thread network key
without a dashboard login.

## Setup and sample devices

Running the image without gateway mounts opens a hardware-free dashboard.
A fresh installer run without a radio also offers this preview and leaves
the gateway uninstalled. The [sample server](../src/native/web/demo.rs)
uses the real page renderers with a separate in-memory inventory. Its
routes cannot sign in a browser, connect an agent or call a live controller.

The [managed installer](../install.sh) stages a new gateway with an empty
`state/.awaiting-setup/` directory. The service cannot start until the
owner chooses a new network or a restore. The [setup server](../src/native/web/migration.rs)
uses a one-time setup code from the installer terminal and runs without
the controller or radio.

- Choosing a new network renames the marker to `state/.starting/`.
  The launcher requests `container-start`. The [entrypoint](../deploy/image-entrypoint)
  runs [startup checks](../src/container.rs) and creates the controller
  identity before OTBR forms the Thread network. The marker lets an
  interrupted start resume. Once both are saved, MatterScout removes it.
- Restoring a [backup](operations.md#move-to-another-linux-host) installs
  the existing identity and network together. The importer records a
  fingerprint of the saved Thread dataset in a private `state/.restore-radio`
  file. The archive cannot supply this file.

OpenThread [names its settings file after the radio](https://github.com/openthread/openthread/blob/main/src/posix/platform/settings.cpp#L77-L98).
On the first start after import, a version probe with automatic attachment
disabled uses disposable storage to discover that name. If the radio changed,
[MatterScout moves the complete settings file](../src/native/transfer/radio.rs)
without overwriting another file. This preserves the router’s operational
address and counters. The controller starts only after the live dataset
matches the imported fingerprint. That check clears the file, so ordinary
starts never reassign a radio. Ambiguous or missing settings stop the restore.

If the launcher finds no radio, multiple radios or a radio it cannot
access, it serves a waiting page. It passes only a status code,
without mounting private state, devices or proxies. The page releases
port `5580` when the hardware is ready.

If `/dev/net/tun` is inaccessible, the normal network forwarder cannot
start. Only the waiting page uses host networking in that case. It runs
as an unprivileged user with a read-only filesystem, no capabilities and
a listener bound to `127.0.0.1`. OTBR and the controller still require
their private network.

## Where requests enter

- The [web server](../src/native/web.rs) serves the [dashboard](dashboard.md)
  as HTML and CSS on all IPv4 interfaces by default. **Local only** binds
  the host port to `127.0.0.1:5580`. The launcher reads `state/dashboard-listen`
  at startup. Custom ports use a separate browser-only listener, leaving
  port 5580 on loopback. For port 80, the managed launcher uses systemd
  socket activation to forward TCP to that listener on loopback port 5581.
  Both launchers pin the slirp4netns port handler to preserve
  peer addresses. Remote browsers must use an IPv4 address, and form
  submissions must match the page origin. Only local clients can reach the
  agent guide, invite exchange and MCP endpoint. A browser session authorizes
  pairing, settings, device controls, backups and gateway maintenance.
- Under systemd, the managed [host helper](../deploy/update.py) can expose
  an owner-only Unix socket at `/host/control`. The [dashboard](../src/native/web/gateway.rs)
  uses it to check releases, install an update, apply dashboard access changes
  or stop the gateway for a move.
  The helper checks the caller’s UID and accepts only releases it offered
  in the last ten minutes. Manual and scheduled checks have separate offers.
  For a move, the dashboard verifies a matching export from the same session
  within the last 15 minutes. The socket accepts no shell commands.
- [Automatic updates](operations.md#automatic-updates) require an explicit
  preference in `state/updates.json`. The controller records the attempt
  before asking the host to install it. A separate systemd job rechecks
  the release digest. Just before stopping the gateway, the installer verifies
  the saved preference and the running service’s invocation ID. Pairing and
  backup operations hold a shared lock that prevents this restart.
- [MCP agents](agents.md) need a separate bearer token for HTTP requests to
  `/mcp`. Local agents can use `~/.local/bin/matterscout mcp` over standard
  input and output. Both transports expose the [same tools](../src/native/mcp.rs) for
  discovery and rule management. An agent can change what happens on a
  future event. The tools cannot directly operate a plug or configure a
  notification destination. Independent shell access carries the permissions
  of the agent's OS account.
- For live [terminal commands](operations.md#daily-checks), the managed launcher
  verifies the running container before using `podman exec`. Commands such as
  `read` and `power` reach the controller through a [private Unix socket](../src/native/ipc.rs).
  In a native build with OTBR running and the controller stopped, a
  one-shot command can take the exclusive store lock itself.

## From pairing to live control

MatterScout can pair Matter-over-Thread devices from multiple vendors.

1. [Bluetooth LE discovery](../src/native/bluetooth.rs) matches the setup
   code to a nearby accessory. Nonzero vendor or product IDs supplied by the
   setup payload or advertisement must agree with the device's Basic Information.
2. The [commissioner](../src/native/commission.rs)
   checks [attestation](../src/native/attestation.rs) against the bundled
   [production trust snapshot](../src/native/trust/README.md). It verifies
   the certificate chain, official certification declaration and proof
   for this pairing session before issuing fabric credentials. An unknown
   issuer fails pairing. Trust updates require a new build. The controller
   does not check for revocation online. The [loopback simulator](../TESTING.md)
   uses a separate test policy.
3. The controller looks for the Network Commissioning endpoint that supports
   Thread. It requires one unambiguous, enabled Thread interface and leaves
   Wi-Fi settings alone. It provisions the Thread network and confirms
   commissioning over IPv6. It uses [Thread service registrations](../src/native/registry.rs)
   to locate devices on its fabric. A registration can outlast a connection.
4. The [interview](../src/native/interview.rs)
   reads the accessory's endpoints and supported clusters. A cluster groups
   related features such as On/Off. Power controls require support for both
   standard commands, On and Off. The [inventory](../src/native/store.rs)
   distinguishes standard contact endpoints from other Boolean State sensors
   using each endpoint's device types. Pairing alone does not guarantee a
   [supported control or reading](dashboard.md#supported-devices).

Live subscriptions determine online status. For up to three report paths,
MatterScout opens one subscription per path. It [groups](../src/native/watch.rs)
four to nine paths into three subscriptions. Larger sets need more
subscriptions, with at most three paths per group. A lost subscription
affects only its group. If a device rejects a group, MatterScout retries
those paths individually.

Devices without supported subscriptions can still offer manual readings.
The [mesh view](../src/native/mesh.rs) combines OTBR topology with device
diagnostics on demand. Incomplete diagnostics can leave a responding
device’s parent unknown.

## How opening a door turns on a light

1. When you save a [door rule](rules.md#door-and-window-rules), the
   [device directory](../src/native/authoring/directory.rs) resolves names
   to node and endpoint IDs. Dashboard and agent edits share a
   [save path](../src/native/management.rs). [Rule storage](../src/rules/records.rs)
   checks revisions and saves the IDs. Renaming the plug leaves the binding intact.
2. The [report handler](../src/native/reports.rs)
   routes messages to [subscriptions](../src/native/watch.rs). The first
   reading after connection establishes a baseline. A later change to open
   triggers the rule.
3. The [runner](../src/native/runner.rs) matches the
   event against enabled [rules](../src/rules.rs). The
   [write queue](../src/native/dispatch.rs) serializes commands per outlet
   while other outlets can make progress. The [policy](../src/native/policy.rs)
   checks for stale or superseded requests.
4. The [controller](../src/native/controller.rs)
   reads the plug’s state after the command. If the reply is lost, it can
   establish a fresh session and read again without repeating the command.
   [Notifications](notifications.md) use [separate queues](../src/native/settings/delivery.rs)
   so a slow Slack request cannot hold up the plug.

Run the [door workflow test](../src/native/workflow_tests.rs) on IPv6
loopback from a source checkout. It needs no radio or saved installation.

```bash
cargo test --locked door_reports_control_the_loopback_outlet -- --nocapture
```

## Device support reports

**Devices → Details → Preview support report** requests a separate,
read-only [metadata survey](../src/native/support.rs) from a paired device.
It asks for numeric hardware and software versions and the device types
and clusters on each endpoint. For server clusters it requests revisions,
feature flags and lists of attribute, command and event IDs. The JSON
includes vendor and product IDs, the gateway version and which clusters
the controller uses. A `partial` flag indicates incomplete data.

The report omits sensor values, event history, serial numbers, private names,
network addresses and credentials. It can still identify a model and firmware
version. **Download JSON** saves the exact preview without querying the
device a second time. Review it before attaching it to a
[device support request](../CONTRIBUTING.md#request-device-support). MatterScout
does not submit it automatically.

## Private state

The managed container mounts the host state directory at `/work/state`
and its `otbr/` subdirectory at `/data`. Keep the whole directory and all
backups out of Git, logs and support requests.

| Path inside `state/` | Contents |
| --- | --- |
| `otbr/` | Thread network settings and credentials |
| `native/identity.bin`, `native/node-*.json` | Controller credentials, pending and paired devices, endpoint inventory |
| `native/labels.json`, `rules.json` | Display names and versioned rules, including paused rules |
| `native/countdowns.json` | Pending motion shutoff timers |
| `access.json` | Browser sessions and agent grants, including credential digests and expiry data |
| `settings.json` | Notification credentials, filters, pause settings and the absolute handler path |
| `scripts/` | Local handlers and any other files stored alongside them |

An [encrypted `.tar.age` backup](operations.md#back-up-the-gateway) carries
all of this persistent state. The [exporter](../src/native/transfer.rs)
compares two reads of the saved files and verifies the encrypted archive
by decrypting it. A live dashboard export also checks the active Thread
dataset. Command-line export requires the gateway and router to be stopped.
Runtime locks, sockets, temporary router files and in-memory notification
queues do not transfer.

[Offline import](operations.md#move-to-another-linux-host) validates the
[archive](../src/native/transfer/archive.rs) in a private staging directory,
adjusts the saved handler path for the destination and installs the state
atomically on a fresh gateway. Import never executes a handler. **Restore
only trusted backups.** Existing access grants can still work and enabled
scripts run with gateway permissions. Expired access stays expired.

On restart, the [timer journal](../src/native/countdown.rs) keeps only recent
shutoffs that still match the rules. The [runner](../src/native/runner.rs)
starts a full new delay only after fresh reports confirm the outlet is on
and all relevant motion sensors are clear.

**Keep the old gateway stopped.** Two controllers must never run with the
same identity.
