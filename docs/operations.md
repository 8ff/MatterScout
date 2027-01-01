# Run and maintain MatterScout

[Updates](#update-an-installation) · [Remote access](#remote-dashboard-and-mcp) · [Backups](#back-up-the-gateway) · [Moving a gateway](#move-to-another-linux-host) · [Troubleshooting](#troubleshooting)

## Daily checks

In the [dashboard](dashboard.md), **Settings → Gateway → Check gateway health** shows Thread attachment, Bluetooth availability and service registrations. Check **Devices** for current readings and subscriptions. Battery-powered devices may take longer to reconnect.

### Service or foreground

Use the Linux account that owns the gateway.

| | Managed gateway | Native build |
| --- | --- | --- |
| Command | `~/.local/bin/matterscout` | `./target/release/matter-gw` |
| One-time sign-in code | `~/.local/bin/matterscout login` | `./target/release/matter-gw auth login` |
| User service | `matterscout.service` | `matter-gw.service` |
| State | `~/.local/share/matterscout/state/` | `state/` in the working directory |
| Border router | Inside the gateway container | Separate `matter-gw-otbr` container |

For a [standalone download](installation.md#standalone-binary), substitute `~/.local/bin/matter-gw` for the native command. Run it from the directory that contains your gateway's `state/`.

| Managed service | Command |
| --- | --- |
| Start | `systemctl --user start matterscout.service` |
| Check status | `systemctl --user status matterscout.service` |
| Follow gateway logs | `journalctl --user -fu matterscout.service` |
| Dashboard update and shutdown logs | `journalctl --user -u matterscout-maintenance.service -n 100` |
| Stop | `systemctl --user stop matterscout.service` |

A running service may still be waiting for the radio. `~/.local/bin/matterscout ready` succeeds once the dashboard accepts sign-ins.

Stop the service before running in the foreground. Use `~/.local/bin/matterscout start` for the managed gateway. For a native build, use `./target/release/matter-gw serve` and run `./target/release/matter-gw down` after the controller exits to stop the router. To preview live events without switching power, start the native router with `up` and the controller with `run --dry-run`.

### Automatic updates

On a managed gateway running as a systemd service, choose **Settings → Gateway → Enable automatic updates**. This is off by default. You can close the browser. For uninterrupted operation after logging out of SSH, [enable startup at boot](installation.md#start-at-boot).

MatterScout checks GitHub once a day for a newer stable release. The first check waits until the service has been running for five minutes. The gateway verifies the download and tests the new image before a brief restart. It defers updates during pairing, while exporting and for 15 minutes after an export.

**Settings → Gateway** shows the installed version and the result of the last automatic check. A failed check retries in an hour. If an installation fails, the gateway waits until the next day to try again. Choose **Disable automatic updates** to return to manual updates.

### Update an installation

[Back up your gateway](#back-up-the-gateway) before upgrading. In **Settings → Gateway → Check for updates**, review the release notes and confirm the version to install. A running managed service restarts automatically. Restart a standalone binary in its original working directory.

**Upgrading from v0.1.2?** On a managed gateway, update once to get the [automatic update switch](#automatic-updates). For a standalone binary installed with `get.sh`, run `~/.local/bin/matter-gw update` in a regular Linux terminal. The old dashboard can reject an update when running inside the router’s namespace.

**Upgrading from v0.1.0 or v0.1.1?** These versions predate encrypted backups. Stop the gateway and keep a private copy of the entire [state directory](#service-or-foreground), including hidden files.

- **Managed service** — Run `~/.local/bin/matterscout update`, then `systemctl --user start matterscout.service`.
- **Standalone v0.1.1 installed with `get.sh`** — Run `~/.local/bin/matter-gw update`. This version installs the update directly.
- **Standalone v0.1.0 or a manually unpacked archive** — [Install the current binary](installation.md#standalone-binary) or [verify and unpack the new archive](installation.md#manual-and-offline-downloads).

Once the upgraded gateway is running, [export a backup](#back-up-the-gateway) before moving it.

The following terminal commands also work with the service stopped. Standalone self-updates require [installation with `get.sh`](installation.md#standalone-binary).

| Task | Managed gateway | Standalone download |
| --- | --- | --- |
| Installed version | `~/.local/bin/matterscout --version` | `~/.local/bin/matter-gw --version` |
| Check GitHub | `~/.local/bin/matterscout update --check` | `~/.local/bin/matter-gw update --check` |
| Install latest stable | `~/.local/bin/matterscout update` | `~/.local/bin/matter-gw update` |

The updater checks the Linux release for your CPU and [verifies the download](../SECURITY.md#downloads-and-updates). It leaves the radio firmware and gateway data in place.

- **Managed service** — The installer tests the image in isolation. If a running service fails to come back, it tries to restore the previous installation and restart it. A stopped service stays stopped and gets no automatic rollback on its next start. Stop a foreground gateway before updating.
- **Standalone download** — The installer switches the executable link after verifying the new version. Previous versions remain in `~/.local/share/matterscout-native/`. For a manual installation, [verify and unpack the new archive](installation.md#manual-and-offline-downloads) and run it from the original gateway directory.
- **Source build** — Test the revision in a separate checkout. Preserve `state/`, rebuild with `cargo build --release --locked` and run `./target/release/matter-gw check-state` before startup. Review changes to the user service.

Check the version and device subscriptions after startup. Reconnect persistent [agent clients](agents.md) to load new tool definitions. Reverting the software cannot undo changes to gateway data.

## Remote dashboard and MCP

**After setup**, open `http://<gateway-ip>:5580/` from a phone or computer on your network. Replace `<gateway-ip>` with the gateway’s IPv4 address, then [sign in](dashboard.md#sign-in). Use a trusted network. HTTP sends codes and session cookies without encryption. Never forward port 5580 to the internet.

In **Settings → Gateway → Dashboard access**, choose **All interfaces** or **Local only**, enter the HTTP port and select **Save dashboard access**. The managed gateway restarts. Reopen it at the new address.

- **All interfaces** on port **5580** is the default, including upgrades. **Local only** limits access to the gateway and SSH tunnels.
- **Custom port** — Use an available port from 1024 to 65535 except 8081. For example, port 9000 gives you `http://<gateway-ip>:9000/`. The local address `http://127.0.0.1:5580/` stays available for recovery and HTTP MCP.
- **Port 80** — Open `http://<gateway-ip>/` without a port number. On a managed Debian gateway, run the following once in an interactive gateway terminal. If needed, the launcher uses sudo to install `authbind` and grant this account access to port 80. The gateway still runs as your regular user.

```sh
~/.local/bin/matterscout listen all 80
```

Backups preserve the address setting and port. Host permissions stay on the original computer. After a move, repeat the port 80 command on the new host if necessary.

To restore the defaults on a running managed gateway, run `~/.local/bin/matterscout listen all 5580`. To restrict access, use `~/.local/bin/matterscout listen local 5580`. For native installations, use `matter-gw listen all 5580` or `matter-gw listen local 5580` and restart the native service. Native ports must be available to your regular user. If running manually, stop the controller and run `matter-gw down` before restarting.

**Use an SSH tunnel** for first-time setup, browser imports, the demo, local-only access or HTTP MCP. Leave the installer running. In a separate terminal on the computer with your browser, replace `operator@gateway.example` with your gateway’s SSH login.

```bash
ssh -o ExitOnForwardFailure=yes -N -L 127.0.0.1:5580:127.0.0.1:5580 operator@gateway.example
```

Keep the tunnel open. For the sample home, [open the demo](http://127.0.0.1:5580/demo). For a real gateway, visit [http://127.0.0.1:5580/](http://127.0.0.1:5580/). [Finish first-time setup](installation.md#finish-setup-in-your-browser) or [request a sign-in code](dashboard.md#sign-in) for a running gateway. The same tunnel carries [MCP](agents.md) at `http://127.0.0.1:5580/mcp` with separate credentials.

In native mode, never forward port 8081. Its unauthenticated router API exposes Thread credentials.

## Back up the gateway

In **Settings → Move or back up your gateway → Export a backup**, choose a unique passphrase of at least 12 characters and download the encrypted `.tar.age` file. Keep a copy off the gateway and store the passphrase separately. **A lost passphrase cannot be reset.**

The gateway can stay online. MatterScout checks the saved Thread network against the live one, reads the files twice and verifies the encrypted archive before download. If the data changes during export, finish pairing or editing and try again.

| Saved data | What carries over |
| --- | --- |
| Thread and Matter | Network settings and keys, controller identity, paired devices and pending pairings |
| Devices and rules | Names, rooms, button labels, rule bindings, paused rules and countdown records |
| Notifications | Channels, filters, webhooks and the contents of `state/scripts/`, including executable handlers |
| Updates | Automatic update preference and last scheduled check on managed gateways |
| Access | Dashboard listening mode and port, browser sessions, agent grants, outstanding codes and invitations with their original expiration limits |

Timers follow the usual [restart checks](rules.md). A pending pairing may still need attention. Live connections, the in-memory event feed and queued deliveries end when the gateway stops. Install host dependencies separately. Browser cookies and agent keys stay on their clients. A new sign-in code from the installer replaces any outstanding browser code.

Use only backups you trust. A restored handler can run with gateway permissions, and an older backup can reinstate access revoked since export. Review [access](agents.md) and [notification settings](notifications.md) after restoring.

### Check a packaged backup offline

On a fresh host, use the [staged installer](installation.md#install-without-starting) and run `~/.local/bin/matterscout setup`. Open **Import backup**, select the file, enter the passphrase and choose **Review backup**. MatterScout decrypts the archive and checks the saved data before showing the device, rule and access counts. Select **Choose another file** to discard the staged copy, then press Ctrl+C in the setup terminal to exit. To test on the original host, use a [standalone binary in a private temporary directory](../TESTING.md#check-a-backup-offline).

After startup, check **Settings → Gateway → Check gateway health** to confirm the radio has joined the saved network.

## Move to another Linux host

**Keep the old gateway stopped while the replacement is running.** Both copies have the same controller identity.

Use the original USB stick or another [base SLZB-07 with Thread firmware](installation.md#prepare-the-usb-radio). To use a different stick, install **v0.1.5 or later** before importing. A backup from v0.1.2 or later works. The destination must be at least as new as the source.

**Original stick broken?** If you already have a backup and the old gateway is off, skip to step 4 on a fresh installation. If you still have the gateway files, [export with the service stopped](#move-from-the-terminal). The original stick can stay disconnected.

Use these steps for a **managed service**. For a native or foreground gateway, [move from the terminal](#move-from-the-terminal).

1. **Prepare the new host.** Check [Linux requirements and serial access](installation.md#prepare-the-host). Use a fresh installation. Import never merges or replaces an existing gateway.
2. **Export on the old host.** [Save a backup](#back-up-the-gateway) once pairing and edits are finished. Wait for the download to complete. The backup captures the state at export time. Avoid further changes until shutdown. If a device or timer changes state during the move, you can [export again with the service stopped](#move-from-the-terminal).
3. **Stop the old gateway.** In the same browser, choose **Settings → Gateway → Stop this gateway for a move** within 15 minutes. If the data changed, export again. Confirm `systemctl --user is-active matterscout.service` reports `inactive` before disconnecting the radio. This shutdown also disables automatic startup.
4. **Connect one prepared stick to the new host.** Run the [gateway installer](installation.md#quick-install) and enter its setup code. If using SSH, point the tunnel at the new host.
5. **Import the backup.** Choose **Import backup**, select the file, enter the passphrase and choose **Review backup**. Check the counts and confirm **Import backup**. Wait for the installer to report that the gateway is ready.
6. **Verify the move.** Sign in and check the Thread network, devices, rules, access, notifications and update preference. Confirm that a device responds before retiring the old host.

At the first start after import, MatterScout matches the saved Thread settings to the connected stick and checks the network before starting the controller. Your devices keep their pairings. Battery-powered devices may take longer to reconnect. Swapping sticks on a running installation skips this process.

Keep the original installation intact until you verify the move. To roll back, stop and disable the replacement first. Reconnect the original stick to the old host and run `systemctl --user enable --now matterscout.service`. Changes made on the new host stay there.

### Move from the terminal

If you launched `matterscout start` in the foreground, press Ctrl+C in its terminal and wait for shutdown. On the old managed host, disable automatic startup and export to a new file.

```bash
systemctl --user disable --now matterscout.service &&
  ~/.local/bin/matterscout export "$HOME/gateway.tar.age"
```

Transfer the encrypted file over a trusted connection. On the destination, [install without starting](installation.md#install-without-starting), connect the radio and import. Start the service only after a successful import.

```bash
~/.local/bin/matterscout import "$HOME/gateway.tar.age" &&
  systemctl --user daemon-reload &&
  systemctl --user enable --now matterscout.service
```

Wait for `~/.local/bin/matterscout ready` to succeed, then run `~/.local/bin/matterscout login` and verify the devices.

Omit the filename from `import` to review the backup in a browser. For an unattended transfer, `--passphrase-stdin` reads one line from a private pipe. Keep passphrases out of shell history.

For a **native installation**, stop both controller and router and disable any native service. Use `matter-gw export FILE` from the gateway directory. On the destination run `matter-gw import FILE` in a directory without `state/`, then `matter-gw check-state` and `matter-gw serve`. Never run `init` during a move.

## Troubleshooting

| Symptom | What to check |
| --- | --- |
| No USB stick detected | For real devices, use the [managed gateway](installation.md#quick-install). Reconnect the original radio on an existing gateway. The waiting page retries automatically. |
| Serial access denied | Verify the [radio model, firmware and permissions](installation.md#prepare-the-usb-radio). Temporary access expires when you unplug the radio. |
| Container or Thread interface unavailable | Check rootless Podman, crun, slirp4netns, access to `/dev/net/tun` and port 5580. Native mode also needs port 8081. |
| Unexpected container or mount | Use the account that installed the gateway. Check the image pin and data paths. The launcher refuses to replace an active or unrelated container. |
| Incomplete saved state | Preserve the files, review the service log and [check your backup](#check-a-packaged-backup-offline). Deleting state can lose your identity or network. |
| Backup refused | Check permissions and free space. Remove unrelated files from the backup set only after identifying and protecting them. The archive limit is 8 MiB before encryption, 1,024 entries and 12 MiB for uploads. |
| Device verification failed | Check `date -u`, the setup code and the [trust snapshot](../src/native/trust/README.md). |
| Pairing stalled | Use **Add device → Scan nearby devices**. Check [Bluetooth on `hci0`](installation.md#prepare-the-host) and [pairing status](dashboard.md#if-pairing-stops). |
| Waiting for reports | Check **Devices** and **Events**. Registrations can outlast a connection. After a power cycle, let the device rejoin before requesting a fresh reading. |

Three consecutive failed health checks at 20-second intervals stop the controller. The user service can restart it. Exit status 78 suspends automatic retries until you resolve the saved-state or setup problem.

Keep raw service logs local. [Redact personal information](../CONTRIBUTING.md#share-diagnostic-information-safely) before sharing a diagnostic report.
