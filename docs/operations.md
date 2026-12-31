# Run and maintain MatterScout

[MatterScout](../README.md) · [Installation](installation.md) · [Dashboard](dashboard.md) · [Troubleshooting](#troubleshooting)

Use the Linux account that owns the gateway. Choose the column that matches
your installation. **Only one controller may use the same identity or radio.**

The [binary-only download](installation.md#standalone-binary) installs the native CLI at `~/.local/bin/matter-gw`. It uses `state/` relative to the working directory. It installs no service or `matter-ai` helper. Use `~/.local/bin/matter-gw auth login` for a configured native gateway.

| | Packaged (`.run` or `./install.sh`) | Native (`cargo build`) |
| --- | --- | --- |
| CLI | `~/.local/bin/matterscout` from any directory | `./target/release/matter-gw` from the checkout |
| User service | `matterscout.service` | `matter-gw.service` |
| State on the host | `~/.local/share/matterscout/state/` | `state/` in the checkout |
| Controller and border router | Both in the `matterscout` container | Controller on the host, router in `matter-gw-otbr` |
| Browser sign-in | `~/.local/bin/matterscout login` | `./matter-ai login` |

## Daily checks

The packaged CLI runs device commands in the active container. Version and
update commands run on the host. For a native build, set
`gw=./target/release/matter-gw` instead.

```bash
gw="$HOME/.local/bin/matterscout"
"$gw" status
"$gw" nodes
"$gw" rule list
"$gw" watch
```

- `status` checks the radio, Thread attachment and service registration.
- `nodes` shows devices and subscription status. Battery devices can take
  tens of seconds to reconnect.
- `rule list` shows enabled and paused rules. Add `--ids` for endpoint numbers.
- `watch` follows events until Ctrl+C. Pass a node number to filter by device.

Keep these command outputs private. They can identify your network, devices, rooms and routines. When [reporting a problem](../CONTRIBUTING.md#share-diagnostic-information-safely), use fictional names and include only the relevant redacted message.

### Service or foreground

For the installed service, run the following commands as needed. Substitute
`matter-gw.service` for the native service.

| Task | Command |
| --- | --- |
| Start | `systemctl --user start matterscout.service` |
| Check the process | `systemctl --user status matterscout.service` |
| Follow logs | `journalctl --user -fu matterscout.service` |
| Stop | `systemctl --user stop matterscout.service` |

The process can be active while the radio is still attaching.
`~/.local/bin/matterscout ready` exits successfully once the packaged dashboard
serves the sign-in page. Check **Devices** separately for subscriptions.

With the user service stopped, you can run the gateway in a terminal.

- **Packaged.** Run `~/.local/bin/matterscout start`. Ctrl+C stops the
  controller, router and private Bluetooth proxy. For a new installation,
  the installer creates a private `state/.starting` directory authorizing
  the first launch to create a network. The gateway removes it once setup
  succeeds. Later starts refuse missing data. To keep existing pairings,
  [restore a backup](#move-to-another-linux-host) before installing.
- **Native.** Use `./target/release/matter-gw serve` on an initialized
  installation. Stop with Ctrl+C, then run `./target/release/matter-gw down`.
  For separate control, `up` starts the router and `run` starts the controller.
  Use `run --dry-run` to preview real events without switching power or
  `run --no-dashboard` for live rules without HTTP. When only the router is
  running, `watch` starts a read-only controller. Stop it before running
  another controller. With both stopped, `nodes` and `rule list` still work
  from the saved inventory.

### Update an installation

**Packaged gateway.** Use the same Linux account that ran `install.sh` or
the `.run` installer. Check the installed version locally, then ask GitHub
whether a newer stable release is available. Both commands work with a
stopped gateway. The check downloads only public release metadata.

```bash
~/.local/bin/matterscout --version
~/.local/bin/matterscout update --check
```

Read the linked release notes, then [stop and back up](#back-up-the-gateway)
before upgrading. Keep the old image and backup until you've verified the
new version. Run the update command in a systemd user session.

```bash
~/.local/bin/matterscout update
```

The updater selects the Linux amd64 or arm64 installer for your host from
[GitHub Releases](https://github.com/8ff/MatterScout/releases), verifies
the [checksums](../SECURITY.md#protect-your-gateway) and tests the image on a
simulated device. It skips drafts, prereleases, older versions and the version
you already have. If the launcher predates this command, run the
[current installer](installation.md#quick-install) once to add it.

- **Running service.** The installer restarts it and waits for dashboard
  readiness. If startup fails, it tries to restore the previous launcher,
  update helper, service and image pin, then restart the old version.
- **Stopped service.** It stays stopped with its previous boot setting.
  Run `systemctl --user start matterscout.service` when ready. The new image
  hasn't been tested with your hardware yet, so this path has no automatic
  rollback on a later start.
- **Foreground gateway.** Stop it with Ctrl+C before updating and restart
  manually afterward.

Service startup always uses the pinned local image. The updater preserves
your state directory and leaves the USB firmware alone. Rollback of the
installed files cannot undo changes to device data. If recovery fails,
keep the gateway stopped and [restore the matching backup](#move-to-another-linux-host).

**Standalone download.** For an installation made with [get.sh](installation.md#standalone-binary), run `~/.local/bin/matter-gw update` and restart the foreground process. The built-in updater uses the latest stable release manifest and switches the link only after verifying the download and binary version. Previous versions and their notices stay in `~/.local/share/matterscout-native/`. This leaves the packaged gateway unchanged.

**Native build.** Test the new revision in a separate checkout, then update
the deployment directory. Preserve `state/`. Cleaning ignored files can erase
it. Run `cargo build --release --locked` and
`./target/release/matter-gw check-state`. Review changes to the user unit
against the installed copy and reload systemd if you update it.

After starting, check device subscriptions and [rules](rules.md). Reconnect
persistent [agent clients](agents.md) to load the latest tool definitions.

## Remote dashboard and MCP

On your local computer, replace the SSH destination with the gateway's account
and hostname. Port 5580 on your computer must be free. Leave the tunnel open.

```bash
DEST=operator@gateway.example
ssh -o ExitOnForwardFailure=yes -N -L 127.0.0.1:5580:127.0.0.1:5580 "$DEST"
```

For the setup dashboard, open [the forwarded port](http://127.0.0.1:5580/) directly. For a running gateway, request a browser sign-in code **on the gateway host** using the command in
the table above, then open [the local dashboard](http://127.0.0.1:5580/).
The tunnel also carries [MCP](agents.md) at `http://127.0.0.1:5580/mcp`.
Agents use separate credentials. The packaged installation publishes only
port 5580 on loopback. The native setup also binds the border router's API
to port 8081 on loopback. Keep that API private. It has no sign-in and can
expose Thread credentials.

## Back up the gateway

Plan a short outage when no pairing or shutoff is pending. Record the
[device and rule counts](#daily-checks), then stop the [service or foreground
controller](#service-or-foreground) and router. Keep the original installation
stopped throughout a move.

For a packaged installation (`.run` or `./install.sh`), run `cd "$HOME/.local/share/matterscout"`.
For a native installation, stay in the checkout. In either case, run this
block from the directory containing `state/`.

```bash
(
  set -eu
  umask 077
  test -s state/native/identity.bin
  test -d state/otbr/thread
  test ! -e state/.starting
  set -- state/otbr state/native
  if [ -f state/rules.json ]; then
    set -- "$@" state/rules.json
  fi
  archive=$(mktemp "$HOME/matterscout-XXXXXXXX.tgz")
  tar --exclude=controller.sock --exclude=countdowns.json -czf "$archive" "$@"
  gzip -t "$archive"
  printf 'Backup saved to %s\n' "$archive"
)
```

**Keep the printed path.** The archive is unencrypted and contains Thread keys
and your Matter controller identity. Store it on protected storage outside
the repository. Verify the backup and keep a second protected copy on another
disk. For a routine backup, restart the original gateway once the archive is
complete.

| Included | Purpose |
| --- | --- |
| `state/otbr/` | Thread network settings and keys |
| `state/native/identity.bin` | Matter controller identity |
| `state/native/node-*.json` | Device inventory and pending pairings |
| `state/native/labels.json` when present | Names, rooms and button labels |
| `state/rules.json` when present | Saved rules and their enabled or paused status |

The archive omits the local socket, pending timers, browser sessions, agent
credentials, invites, notification settings and handlers. If you use
[notifications](notifications.md), separately protect `state/settings.json`
and any reviewed programs from `state/scripts/`. Settings can contain a Slack
webhook URL.

### Check a packaged backup offline

For a native build, use the [native backup check](../TESTING.md#check-a-backup-offline).
For an installed package, this Bash example extracts a trusted backup to a
temporary directory. It runs the local image without a radio or network, with
the restored copy mounted read-only. It removes the temporary copy on exit.

```bash
(
  set -eu
  umask 077
  read -r -p 'Full backup path? ' archive
  image=$(<"$HOME/.local/share/matterscout/image-id")
  image=${image#sha256:}
  [[ $image =~ ^[0-9a-f]{64}$ ]]
  copy=$(mktemp -d)
  trap 'rm -r -- "$copy"' EXIT
  mkdir -m 700 "$copy/state"
  tar --no-same-owner -xzf "$archive" -C "$copy"
  podman --remote=false run --rm --pull=never --network=none --http-proxy=false --cap-drop=all \
    --workdir /work --volume "$copy/state:/work/state:ro" \
    --volume "$copy/state/otbr:/data:ro" \
    --entrypoint /usr/local/bin/matterscout "$image" check-state
)
```

Look for **Offline check passed** and compare the counts with your notes.
`check-state` counts enabled rules. `rule list` includes paused rules too.
Only the matching radio can confirm attachment to the restored network.

## Move to another Linux host

The same backup also works when switching from a native build to the package.
Never merge two state directories or start two copies of the same identity.

1. **Prepare the destination.** Check [Linux prerequisites](installation.md)
   and serial permissions. Leave `state/` absent. For a package, restore the
   data before running the installer. For a native deployment, build in a
   fresh checkout and skip first start.
2. **Stop the old gateway and [verify a fresh backup](#back-up-the-gateway).**
   To prevent automatic startup on the old host, run
   `systemctl --user disable --now matterscout.service` if you enabled the
   packaged unit, or substitute `matter-gw.service` for the native unit.
3. **Transfer the archive from the original machine.** Replace the example
   SSH destination. This sends a private copy to the new host and prints its
   full path there. For a local move, skip this transfer and use your
   existing archive.

   ```bash
   DEST=operator@gateway.example
   read -r -p 'Full backup path? ' archive
   ssh -T "$DEST" '
     set -eu
     umask 077
     file=$(mktemp "$HOME/matterscout-XXXXXXXX.tgz")
     cat > "$file"
     gzip -t "$file"
     printf "Received %s\n" "$file"
   ' < "$archive"
   ```

4. **Restore on the destination.** Use only the trusted archive you just
   verified. For a native deployment, change the `base` line to the path of
   your checkout. The block stops if `state/` already exists. Investigate any
   mismatch before starting.

   ```bash
   (
     set -eu
     umask 077
     read -r -p 'Full backup path? ' archive
     base="$HOME/.local/share/matterscout"
     mkdir -p "$base"
     cd "$base"
     mkdir -m 700 state
     tar --no-same-owner -xzf "$archive"
     test -s state/native/identity.bin
     test -d state/otbr/thread
   )
   ```

5. **Move the same USB radio.** For a package, install the service without starting it.

   ```sh
   curl -fsSL https://raw.githubusercontent.com/8ff/MatterScout/main/get.sh | sh -s -- --gateway --no-start
   ```

   [Check the transferred archive](#check-a-packaged-backup-offline). After it passes,
   run `systemctl --user daemon-reload` followed by
   `systemctl --user enable --now matterscout.service`. For a native build,
   use `./target/release/matter-gw check-state` followed by
   `./target/release/matter-gw serve`. Never run `init` to restore a network.
   Confirm [live behavior](../TESTING.md#live-acceptance-checks) and rule
   assignments before retiring the old installation.
6. **Restore access and notifications.** Request a fresh browser sign-in and
   issue [new agent credentials](agents.md). Reinstall trusted handlers and
   configure their paths and Slack webhook in **Settings**. Packaged handlers
   run inside the container under `/work/state/scripts/`. See
   [notifications](notifications.md) for available interpreters and permissions.
   Select **Rule actions** for any channels used in saved rules.

To roll back, stop the new controller and router before moving the stick back.

## Troubleshooting

| Symptom | Check |
| --- | --- |
| No USB stick detected | The Docker trial has no USB access. Use the [gateway installer](installation.md#quick-install) for real devices. If an installed gateway starts without its radio, reconnect the same stick. The waiting page retries automatically. When it closes, allow a minute for Thread to start, then refresh the dashboard. |
| No SLZB-07 or permission denied | Check the base model, firmware and [serial permissions](installation.md). Temporary ACLs disappear on unplug. A user manager started before a group change needs to restart. |
| Thread network interface unavailable | Check that `/dev/net/tun` is a character device the gateway account can read and write. [Prepare the host](installation.md#prepare-the-host) before retrying. |
| Container won't start | Check rootless Podman, crun, slirp4netns, `/dev/net/tun` and port 5580. Native mode also needs port 8081. Stop the old gateway before switching modes. |
| Unexpected container or mount | Use the account that installed the gateway. Check the image pin, container name, labels and data paths. The launcher refuses to replace an active or unrelated container. |
| Saved state is incomplete | Check the service log and [verify the backup](#check-a-packaged-backup-offline). Keep the data intact while diagnosing. Deleting files can lose the controller identity or network. |
| Device verification failed | Confirm UTC time with `date -u`, verify the setup code and check the [production trust snapshot](../src/native/trust/README.md). |
| Waiting for reports | Use `nodes` and `watch`. `registrations` lists Thread leases, which can outlive a connection. Its fabric numbers are temporary group labels. |
| A plug stopped responding after a power cycle | Allow it to rejoin. Run `read NODE` with the number from `nodes` before retrying a command. A normal power cycle requires no reset. |
| Pairing stalled | `scan` listens for Matter Bluetooth advertisements for ten seconds. Check BlueZ and the powered `hci0` adapter. For an interrupted addition, [check pairing status](dashboard.md) and try `refresh NODE`. |

The controller checks USB access, Thread attachment and service registration
every 20 seconds. Three consecutive failed checks stop the controller. The
user service can restart it. The native service also checks for a vanished
router process twice, one second apart. If either service exits with status
78, check the saved data before starting it again. Both units suspend
automatic retries for this status.

Before sharing a report, remove device identifiers, private labels, setup
codes, tokens and network information. Keep raw service and router logs local.
