# Inside MatterScout

[MatterScout](../README.md) runs one Rust controller for a Matter fabric, a
group of devices with a common root of trust. The controller listens for
reports, applies rules and checks the results. The browser and AI agents
can disconnect without interrupting that work.

![Packaged MatterScout. The dashboard, MCP and CLI reach one Rust controller that shares a rootless Podman container with the OpenThread Border Router. The host provides storage, a USB Thread radio and Bluetooth LE for pairing.](images/architecture.svg)

## Where the processes run

Both [installation modes](installation.md) use the same controller and
OpenThread Border Router (OTBR). The base SLZB-07 USB radio belongs to OTBR.
The host's Bluetooth adapter handles setup.

| Component | Packaged (`.run` or `./install.sh`) | Native (`cargo build`) |
| --- | --- | --- |
| systemd user service | [`matterscout.service`](../deploy/matterscout.service) | [`matter-gw.service`](../deploy/matter-gw.service) |
| Controller | Inside the rootless `matterscout` container with OTBR | Host process that [joins the router's network namespace](../src/stack.rs) |
| Ports forwarded to host loopback | `5580` for the dashboard and HTTP MCP | `5580` plus `8081` for OTBR |
| Persistent state on the host | `~/.local/share/matterscout/state/` | `state/` under the checkout |

In the packaged installation, systemd starts the [host launcher](../deploy/matterscout)
at `~/.local/bin/matterscout`. The launcher starts the pinned [image](../Containerfile)
and a filtered D-Bus proxy. The controller can reach the host's BlueZ service
through `/host/bluez`. The container has no Podman socket.

Inside the container, [`/usr/local/bin/matterscout`](../deploy/image-cli)
drops Linux capabilities before running the Rust binary. Its container UID 0
maps to the installing user's unprivileged host UID. OTBR retains the network
capabilities it needs inside the container.

The [entrypoint](../deploy/image-entrypoint) runs [startup checks](../src/container.rs)
before OTBR starts. A fresh installation creates the controller identity
before forming the Thread network. A temporary `.starting` directory marks
that first start so it can resume after an interruption. A normal restart
requires the saved controller identity and Thread network. Follow the
[recovery guide](operations.md#move-to-another-linux-host) to preserve pairings.

The packaged [OTBR REST API](../src/router.rs) listens on `127.0.0.1:8081`
inside the container only. **In native mode, the same port is also available
on host loopback.** The router API has no dashboard login and can return the
Thread network key. Keep this port private.

## Setup and sample devices

With no gateway mounts, the [image](../Containerfile) starts the setup dashboard. The [sample server](../src/native/web/demo.rs) uses the same page renderers and a separate, in-memory inventory. Its routes cannot invoke the live controller, sign in a browser or connect an agent. The managed launcher explicitly requests `container-start` after preparing devices and state. When a configured gateway starts without its radio, the launcher serves a waiting page without mounting the private state, devices or proxy. It releases the port before resuming the gateway.

If the account cannot use `/dev/net/tun`, the normal network forwarder cannot start. In that case only the status page uses host networking. It runs as an unprivileged user with all capabilities dropped, a read-only filesystem, no gateway mounts and a listener bound to `127.0.0.1`. The router and controller still require their private network.

## Where requests enter

- The [web server](../src/native/web.rs) delivers the [dashboard](dashboard.md)
  as HTML and CSS through `http://127.0.0.1:5580/`. A browser session
  authorizes pairing, settings and device controls.
- [MCP agents](agents.md) need a separate bearer token for HTTP requests to
  `/mcp`. Local agents can use `~/.local/bin/matterscout mcp` over standard
  input and output. Both transports expose the [same tools](../src/native/mcp.rs) for
  discovery and rule management. An agent can change what happens on a
  future event. The tools cannot directly operate a plug or configure a
  notification destination. Independent shell access carries the permissions
  of the agent's OS account.
- For [terminal commands](operations.md#daily-checks), the packaged launcher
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

Live subscriptions determine online status. MatterScout subscribes to up to
three paths independently. Larger devices use [groups](../src/native/watch.rs)
of up to three paths per subscription, so four to nine paths fit into three
subscriptions. A lost subscription affects its group. Devices with more paths
may need additional subscription capacity.

A paired device with no
supported subscriptions can still offer manual readings. The
[mesh view](../src/native/mesh.rs) combines OTBR topology with device
diagnostics on demand. A responding device can have an unknown parent
when those diagnostics are incomplete.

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
   reads the plug's state after the command. If the reply is lost, it can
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

The packaged container mounts the host state directory at `/work/state` and
the same `otbr/` subdirectory at `/data`. Keep the entire directory and
its [backups](operations.md#back-up-the-gateway) out of Git.

| Path inside `state/` | Contents |
| --- | --- |
| `otbr/` | Thread network settings and credentials |
| `native/identity.bin`, `native/node-*.json` | Controller credentials, pairings and endpoint inventory |
| `native/labels.json`, `rules.json` | Display names and versioned rules |
| `native/countdowns.json` | Motion timer recovery hints. A restart requires fresh readings before starting a full new delay. |
| `access.json` | Browser and agent access records, including credential digests |
| `settings.json`, `scripts/` | Notification settings, including any Slack webhook, and trusted local handlers |
