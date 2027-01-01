# Security and private data

Use a trusted Linux host and a dedicated, unprivileged account. Anyone signed in to the dashboard can control devices, change settings, grant agent access and export the gateway.

## Report an issue privately

Use **Report a vulnerability** if available. See [GitHub’s private reporting instructions](https://docs.github.com/en/code-security/how-tos/report-and-fix-vulnerabilities/report-privately). Otherwise, open a public issue asking only for a private contact.

In the private report, include the version or commit, expected behavior, impact and a minimal example with fictional data. Omit credentials, QR labels, household details, raw logs, backups and gateway state.

## Protect your gateway

- **Storage.** Keep `~/.local/share/matterscout/state/` private (mode `0700`). Native gateways use `state/` in their working directory. Protect the launcher, binaries and scripts too.
- **Network.** The live dashboard listens on **all IPv4 interfaces** by default, including after an upgrade. HTTP is unencrypted on every port. Keep it off the internet. On a shared or untrusted network use **Settings → Gateway → Dashboard access → Local only** and [connect over SSH](docs/operations.md#remote-dashboard-and-mcp). HTTP MCP stays local. The managed gateway keeps the router API on port `8081` inside its container. Native gateways also expose it on host loopback, where other users can read Thread credentials without signing in.
- **Setup.** USB status and sample pages require no login. Demo visitors share temporary data, so use fictional information. Browser setup and import require a separate one-time code from the terminal. It expires in 10 minutes.
- **Pairing.** Keep QR labels and setup numbers private. Use `~/.local/bin/matterscout pair --hidden` or the native binary’s `pair --hidden` prompt. Pairing uses a [local trust snapshot](src/native/trust/README.md) and does not check revocations online.
- **Notifications.** Protect Slack webhooks as credentials. [Local handlers](docs/notifications.md#install-a-local-handler) can read gateway data. Review their code, restrict directory access and treat labels and messages as untrusted input.
- **Support.** Review [optional device reports](docs/dashboard.md#request-support-for-a-device) before sharing. They can identify the model, versions and capabilities. Keep logs, household screenshots and raw MCP inventory private.

### Browser and agent access

A signed-in browser can check for updates and confirm installation on supported gateways. On the managed service, it can also turn automatic updates on or off. Stopping and disabling a managed gateway for a move requires a matching export from that browser session within the last 15 minutes. Confirm the download finished before stopping.

[MCP agents](docs/agents.md) can read inventory and edit or delete rules, including notification rules. Remote models may receive names, readings and rules. Agent tools cannot install updates, stop the gateway or export backups. The local stdio bridge uses the owner’s permissions. To limit agents to these tools, use HTTP without shell, filesystem or controller socket access.

### Backups and moves

[Encrypted exports](docs/operations.md#back-up-the-gateway) include the controller identity, Thread credentials, access records, notification secrets and local scripts. Use a unique passphrase of at least 12 characters and at most 256 bytes. Store it separately. There is no reset. Keep older unencrypted archives private. The import wizard accepts only encrypted MatterScout exports.

**Import only trusted backups.** Restored handlers can run with gateway permissions after startup. [Stop the original gateway](docs/operations.md#move-to-another-linux-host) and move its USB radio. Never run two copies of the same controller.

Restoring preserves the original expiry times for browser sessions, pending codes, invites and temporary agent access. Permanent keys never expire. A new installer sign-in code replaces any pending browser code. **Older backups can restore revoked access and unexpired invitations used after export.** Check the destination clock, review access, revoke unwanted grants again and make a fresh backup.

### Downloads and updates

The [quick install](docs/installation.md#quick-install) runs [get.sh](get.sh) from `main`. Standalone updates use an embedded copy. Both check the download against the release’s `SHA256SUMS`.

[Managed updates](docs/operations.md#update-an-installation) also check GitHub’s asset digest. Both checks rely on the same GitHub repository, `8ff/MatterScout`. To verify the build separately, [check the attestation](docs/installation.md#manual-download) before installing.

Update checks contact GitHub over HTTPS. They run on request or, if you [enable automatic updates](docs/operations.md#automatic-updates), daily on the managed gateway. Failed checks retry after an hour. Backups preserve this choice. GitHub sees your IP address and ordinary request metadata. MatterScout sends no credentials, installed version or household data.

### Radio firmware

Only the local [flash command](docs/installation.md#convert-a-zigbee-stick-to-thread) can replace Zigbee firmware. It checks the USB model and pins the flasher image by digest. The isolated flasher receives one serial device and runs without network access or gateway data. After confirmation, the host checks the firmware size and SHA-256. The flasher checks the image metadata before writing and reads the version back afterward. Leave the stick connected until the command finishes.

## If access is shared accidentally

Run these commands as the account that installed the managed gateway.

| Action | Command |
| --- | --- |
| List agent and invite IDs and browser count | `~/.local/bin/matterscout auth status` |
| Revoke a key or invite | `~/.local/bin/matterscout auth revoke ID` |
| Sign out all dashboard browsers and cancel the pending sign-in code | `~/.local/bin/matterscout auth logout` |

For a standalone installation, substitute `~/.local/bin/matter-gw auth` in the gateway’s working directory. For a source build, substitute `./matter-ai` in the checkout.

If a setup code was shared, stop setup and restart it to get a new code. Signing out dashboard browsers leaves agent access intact. Review settings and rules after revoking access. Rules can remain active after their author disconnects.

Replace exposed webhooks at the provider and in **Settings**. If the controller identity or Thread dataset leaks, restrict access to the host and backups. Revoking dashboard access leaves network credentials unchanged.
