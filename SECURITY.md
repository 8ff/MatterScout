# Security and private data

MatterScout runs on a trusted, single-owner Linux host. Access can affect physical devices. Only grant it to people, scripts and agents you trust with those controls.

## Report an issue privately

On GitHub, use **Security and quality → Report a vulnerability** if the repository offers it. See [GitHub's private reporting instructions](https://docs.github.com/en/code-security/how-tos/report-and-fix-vulnerabilities/report-privately). If the option is missing, open an issue asking only for a private contact. Leave sensitive details out of the public issue.

Include the affected revision, expected behavior, observed impact and a minimal example with fictional data. Keep credentials, QR labels, household details and raw gateway state out of the report.

## Protect your gateway

- **Installation.** Use a dedicated, unprivileged account. The managed installer and `./install.sh` store private data in `~/.local/share/matterscout/state/`. A [native build](docs/installation.md#build-and-test) uses `state/` in its working directory. Keep this directory at mode `0700`. Protect the launcher, binaries, scripts and [backups](docs/operations.md#back-up-the-gateway).
- **Downloads.** [get.sh](get.sh) runs code from the main branch and checks the GitHub release against `SHA256SUMS` from the same repository. The standalone `matter-gw update` command uses a copy of that script embedded in the binary. Review the script first or [download and verify a specific version](docs/installation.md#manual-download) before installing.
- **Setup dashboard.** The setup, sample and missing-radio pages require no login. Keep them on loopback. The sample home is shared by visitors to that process. Enter only fictional data. Stopping it clears the sample home. Pairing, agent access and real controls require a configured gateway.
- **Updates.** On a managed gateway, only an explicit [update command](docs/operations.md#update-an-installation) contacts GitHub for release checks. It sends no credentials, installed version or household data. GitHub sees ordinary request metadata including your IP address. The updater trusts the public `8ff/MatterScout` repository over HTTPS and verifies the installer against GitHub's asset digest and the release's `SHA256SUMS`. Both come from the same release authority. For a separate [build attestation check](docs/installation.md#quick-install), verify the installer manually before running it.
- **Network.** The package publishes the dashboard and HTTP MCP on `127.0.0.1:5580`. The router management API on port `8081` stays inside the container. A native build also exposes this API on host loopback. It has no sign-in and can expose Thread credentials to other local users. For remote access, [tunnel only port 5580](docs/operations.md#remote-dashboard-and-mcp).
- **Browsers and agents.** A signed-in browser can change settings and control devices. An agent grant can read inventory and change or delete rules, including rules that trigger notifications. A remote model may receive names, readings and rules. The local stdio bridge uses the gateway owner's permissions. For access limited to the advertised tools, give the agent [HTTP access](docs/agents.md) without shell or filesystem access.
- **Notifications.** Treat Slack webhooks as credentials. A [local handler](docs/notifications.md#install-a-local-handler) can access gateway data. Review its code, keep its directory private and treat incoming labels and messages as untrusted text.
- **Pairing.** Treat QR labels and setup numbers as private. For a hidden terminal prompt, use `~/.local/bin/matterscout pair --hidden` or `./target/release/matter-gw pair --hidden` for a native build. Pairing checks the [bundled production trust snapshot](src/native/trust/README.md) locally. It does not check current revocations online.
- **Device support.** The optional [support report](docs/dashboard.md#request-support-for-a-device) identifies the model, versions and capabilities. Review it before sharing. A description alone is enough for a public issue. Keep logs, screenshots with real names and raw MCP inventory private.

## If access is shared accidentally

On a packaged gateway, run `~/.local/bin/matterscout auth status`. Revoke a leaked invite or key with `~/.local/bin/matterscout auth revoke ID`. Use `~/.local/bin/matterscout auth logout` to sign out every browser. For a native build, replace `~/.local/bin/matterscout auth` with `./matter-ai`.

Browser and agent access are independent. Review existing rules and settings after revoking access. A rule can stay enabled after its author disconnects.

Replace a leaked webhook at its provider before updating Settings. If a controller identity or Thread dataset is exposed, restrict access to the affected host and backups. Revoking dashboard access does not change those network credentials.
