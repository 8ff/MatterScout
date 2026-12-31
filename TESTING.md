# Testing MatterScout

**Start without hardware.** On Linux, run these commands from the project root with a current stable Rust toolchain, the [build prerequisites](docs/installation.md#build-and-test) and IPv6 loopback. Use a separate checkout for development if a service runs from your installation directory.

```bash
cargo test --locked
cargo run --locked -- check
```

The first command runs the default Rust suite. The second pairs a simulated accessory, restarts the controller, checks button and motion rules and power-cycles the accessory. Look for `Passed  •  temporary controller state removed`. The simulator uses temporary files and local sockets. It needs no USB stick, Bluetooth adapter, Podman or existing gateway state.

| Goal | Requirements |
| --- | --- |
| [Check a release](#release-checks) or [test one feature](#focused-tests) | Linux, Rust and an executable temporary directory |
| [Inspect dashboard layouts](#browser-checks) | Generated sample pages. Python and Playwright are optional |
| [Check a backup offline](#check-a-backup-offline) | Trusted private archive and a release binary |
| [Exercise the dashboard and agents](#running-gateway-checks) | Running test gateway and authorized access |
| [Test pairing, controls and recovery](#live-acceptance-checks) | Dedicated test network, radio and test devices |

## Package checks

Run the host tests from the project root with Bash, GNU coreutils, diffutils, OpenSSL and Python 3.11+. They use temporary homes, mock services and simulated devices. They never start a gateway in your account. The documentation test checks local links and parses JSON and shell examples without running them.

```bash
python3 -I tests/docs.py
python3 -I tests/download.py
./tests/installer.sh
./tests/launcher.sh
python3 -I tests/update.py
```

The [binary download test](tests/download.py) supplies local x86-64 and ARM64 release fixtures. Its optional argument exercises the embedded updater after a debug build. The [updater test](tests/update.py) starts a temporary HTTPS server on loopback with a short-lived test certificate. It checks version ordering, a metadata-only check, redirects, unavailable releases, invalid certificates, incomplete downloads and checksum failures. The [installer tests](tests/installer.sh) cover migration from the previous launcher, local edits, a changed image or service, stopped upgrades and recovery after failed restarts.

To test the first browser visit against a locally built image, run `python3 -I tests/webui.py podman IMAGE_ID` or `python3 -I tests/webui.py docker IMAGE_NAME`. The test uses an ephemeral loopback port, exercises sample power and button controls, and checks that Ctrl+C stops the default command.

On x86-64 or ARM64 Linux with rootless Podman, run `./install.sh --check` to build the real container and exercise the accessory simulator. This can take time on a cold cache. For startup and recovery, follow the [virtual Thread radio checks](tests/virtual-radio/README.md). They boot the packaged image twice with simulated radios, check the dashboard and Thread service registration, and ensure that unmarked empty state is rejected. These checks cover different layers. The virtual radios test Thread networking. The accessory simulator tests Matter.

Use `python3 tools/production_paa.py` to verify the bundled trust data offline. The [trust guide](src/native/trust/README.md) lists dependencies and the optional upstream comparison.

### Check the public source tree

Run these checks in a Git checkout on x86-64 or ARM64 Linux with Python 3.11 or newer. The first command populates Cargo's cache. The remaining commands run offline.

```bash
cargo fetch --locked --target "$(rustc -vV | sed -n 's/^host: //p')"
python3 -I tests/public_files.py
python3 -I tests/public_files.py --staged
python3 tools/rust_notices.py target/notices/RUST-NOTICES.txt
```

The [public file check](tests/public_files.py) first checks the working tree, including new files Git would add. Run it again with `--staged` after staging the intended changes. This checks the Git index even if you have since edited a file locally. Both modes reject symbolic links, ignored files, unexpected paths and recognizable credential formats. They add empty private-file fixtures to a disposable copy and compare the source list with Cargo's package contents outside Git. Use `--git-only` to run the source checks without invoking Cargo.

When adding a public file, check [Git exclusions](.gitignore) and the [Cargo include list](Cargo.toml). For a new build input, also update the matching [Podman](.containerignore) and [Docker](.dockerignore) lists. The installer reads the Podman list and accepts literal files or `*.rs` and `*.css` in named directories. The [notice generator](THIRD_PARTY.md#rust-dependencies) verifies Linux crate archives against the lockfile.

**Before pushing**, inspect `git diff --cached`, all commits and tags you intend to share, author and committer metadata, deleted files and images. The check covers one snapshot and a limited set of patterns. It cannot recognize every secret, setup number or household name. Use `git ls-files --cached --ignored --exclude-per-directory=.gitignore` to investigate an exclusion conflict locally. Keep [private data](SECURITY.md) out of issues and build logs.

### Assemble a local release

Run the [public source checks](#check-the-public-source-tree) and [release checks](#release-checks) from a clean commit. Confirm the version in `Cargo.toml`, the image label in `Containerfile` and the [installer examples](docs/installation.md#quick-install) agree. Choose an empty destination.

```bash
./tools/package-linux.sh dist/candidate
(cd dist/candidate && sha256sum --check SHA256SUMS)
python3 -I tests/update.py dist/candidate
```

The script uses Python 3.11+ to check the clean Git snapshot before archiving it, builds the Linux application for the host architecture in Podman and tests the native binary, complete image and installer with the simulator. It verifies the Ubuntu package inventory and includes the release commit in the image labels. It publishes nothing. The final command downloads the real installer from a loopback fixture and exercises an upgrade with mock Podman and systemd. Keep the [corresponding sources and notices](THIRD_PARTY.md) available with the binary.

Before publishing, test installation and backup recovery on a dedicated machine. The simulator cannot verify physical Bluetooth range, USB reconnection, startup before login or compatibility with an untested product.

### Publish with GitHub Actions

The [Linux release workflow](.github/workflows/release.yml) rehearses packaging on pushes to `main` and under **Actions → Linux release → Run workflow**. The [native builds](.github/workflows/package.yml) run on separate amd64 and arm64 runners. They test the native executable, OCI archive in Docker, Podman installation check and updater. Actions compares the two source archives and assembles a short-lived artifact with the combined checksums. Only pushing a matching stable tag in `8ff/MatterScout` publishes a release.

1. Review the release diff, especially changes to installation, state formats and workflows. Choose a new stable version, update `Cargo.toml`, `Cargo.lock`, the image label, README download links and the installation examples together. Merge to `main` and check both workflows on that commit.
2. From the tested commit on `main`, push a single tag of the form `vMAJOR.MINOR.PATCH`. For example, the following commands **publish 0.1.1** after all release checks pass.

   ```bash
   git tag v0.1.1
   git push origin refs/tags/v0.1.1
   ```

3. Watch the tag run. It checks that the commit is on `main`, reruns [CI](.github/workflows/ci.yml), builds and tests the package, and records GitHub build attestations. Only the release publisher can write to the repository. It uploads a draft and checks GitHub's SHA-256 digests before publishing. The workflow uses the built-in GitHub token. No personal token or signing key belongs in the repository.
4. Check [Releases](https://github.com/8ff/MatterScout/releases) for the source ZIP, `SHA256SUMS` and four files per architecture (installer, native archive, OCI image and crate sources). Test `matterscout update --check` from an older test installation, update and confirm that a second check says it is current.
5. After publication, [Publish container](.github/workflows/container.yml) verifies the release attestations, combines the two tested OCI archives into a single index, pushes the version tag and attests its digest. It checks the latest release again before publishing `ghcr.io/8ff/matterscout:latest`. Only this job needs permission to write packages. Use **Actions → Publish container → Run workflow** on `main` to retry from the existing stable release if necessary.
6. Confirm that [the package](https://github.com/8ff/MatterScout/pkgs/container/matterscout) is public, pull it anonymously on both architectures and run the [documented trial](README.md#try-it-without-hardware). Check that both tags resolve to the same index digest.

If upload or digest verification fails, inspect the draft before retrying. Never move a published tag or replace files for an existing version. Restrict who can push release tags and consider enabling [immutable releases](https://docs.github.com/en/code-security/concepts/supply-chain-security/immutable-releases).

## Release checks

Install the `rustfmt` and `clippy` components if missing. The following sequence stops at the first failure. The [Linux CI workflow](.github/workflows/ci.yml) also runs the [browser checks](#browser-checks).

```bash
(
  set -eu
  cargo fmt --all -- --check
  cargo clippy --locked --all-targets -- -D warnings
  RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --document-private-items
  cargo test --locked
  cargo test --locked --bin matter-gw native::runner::workflow_tests -- --ignored --test-threads=3 --nocapture
  cargo build --locked --release
  ./target/release/matter-gw check
)
```

Open `target/doc/matter_gw/index.html` for the generated Rust documentation. The check includes private modules so contributors can follow the controller internals.

The extra workflow tests use a **real clock**. Allow about 90 seconds when they run in parallel. They check the full motion delay across a subscription heartbeat and recovery after a simulated power loss, with and without a direct read. The shorter `check` command advances a simulated clock for the delay.

The default suite also skips a [Bluetooth hardware test](#bluetooth-discovery). Keep the workflow filter when passing `--ignored` on a machine without a radio. Once dependencies are cached, add `--offline` alongside `--locked` to avoid fetching crates.

Some tests execute temporary shell scripts. If the system temporary directory has `noexec` set, point `TMPDIR` to a private directory on a filesystem that permits execution. For a memory-constrained build, add `-j 2` alongside `--locked` to limit concurrent compilation.

### Repeat the simulator

For a longer run, use a disposable Linux network namespace with only its loopback interface. This optional check needs unprivileged user namespaces, `unshare`, `ip` from iproute2 and GNU `timeout`. Build the release binary first.

```bash
unshare -Urn bash -eu -c '
  ip link set lo up
  for i in $(seq 1 32); do
    echo "Cycle $i of 32"
    timeout --kill-after=5s 75s ./target/release/matter-gw check
  done
'
```

## Focused tests

These checks are part of the default suite. Use them when iterating on a change. Run each filter with `cargo test --locked FILTER`, for example `cargo test --locked authoring`.

| Filter | Behavior to check |
| --- | --- |
| `authoring` | Dashboard and MCP rule edits through a disposable inventory, Unix socket and authenticated HTTP. A rename preserves the original destination even if another device takes the old name. Stale drafts fail after button labels change. |
| `documentation_rule_examples` | The README, rules, notifications and agent guides use a fictional inventory. Each published JSON rule must resolve and produce a preview. |
| `native::labels`, `native::dashboard::links` | Duplicate labels, readable rule summaries, JSON previews, paused rules and outdated forms. |
| `contact`, `door` | A recognized MYGGBETT can switch an outlet. Unknown Boolean sensors can only send notifications. Initial values, repeated reports, expired commands and reconnects must leave the outlet alone. |
| `native::runner::workflow_tests` | A simulated outlet responds to button, contact and motion events. A matching door action or a change to the motion delay cancels a pending shutoff. |
| `auth`, `access_tests` | Login codes, remembered sessions, expiry, invite claims and revocation. Dashboard cookies and agent credentials are separate. |
| `native::settings`, `settings_tests` | Channel selection, form handling, script permissions, payloads, timeouts and duplicate notifications. Tests use local handlers and need no Slack workspace. |

Run the two binary integration tests individually to check access management and MCP stdio discovery across supported protocol versions. Each uses a temporary working directory.

```bash
cargo test --locked --test auth_cli
cargo test --locked --test mcp_stdio
```

The rest of the suite covers commissioning and interruption recovery, Bluetooth framing, registration and report parsing, the radio map, controller ownership and shutdown.

## Browser checks

Generate fictional pages without starting a server.

```bash
MATTER_GW_SAMPLE_PAGES=1 cargo test --locked dashboard_samples
```

Open `target/dashboard-samples/home.html` directly in a browser. Inspect `rules.html`, `mesh.html` and `settings.html` the same way. Other samples include pairing progress, expired forms, long names, duplicate names, a large inventory, sign-in retries and example agent access. The pages use dummy tokens. Navigation and form submissions require the [running dashboard](#running-gateway-checks).

For repeatable layout checks, install Playwright in a local virtual environment. Setup downloads the Python package and browser. The test serves only fictional local pages with page scripts disabled. It uses Chromium by default.

```bash
python3 -m venv target/layout-check
target/layout-check/bin/python -m pip install --only-binary=:all: playwright==1.66.1
target/layout-check/bin/python -m playwright install --only-shell chromium
target/layout-check/bin/python tests/dashboard_layout.py
```

With an existing Chromium installation, skip the browser download and append `--chromium /path/to/chromium` to the test command. To save phone and desktop previews of the fictional data, append `--widths 390 1440 --screenshots target/screenshots`.

For optional cross-browser checks, install Playwright's Firefox and WebKit builds. Use the same sample pages for each browser.

```bash
target/layout-check/bin/python -m playwright install firefox webkit
target/layout-check/bin/python tests/dashboard_layout.py --browser firefox
target/layout-check/bin/python tests/dashboard_layout.py --browser webkit
```

The test downloads both complete and partial support reports with the dashboard security policy in place, compares each file with its preview and checks that downloads trigger no further network requests. The default run measures each page at 20 widths with both system appearance preferences. Look for `0 failed`. Checks cover clipped controls, overlapping readings, folded and expanded rule editors, a 14-pixel text minimum at default zoom and a 7:1 contrast target for text on solid surfaces. Mesh samples exercise changing parents, cycles, disconnected routers, missing values and long labels. Each reported link should reach both radio icons, avoid text and match one table row.

To regenerate the documentation screenshots under `docs/images/`, run `target/layout-check/bin/python tools/screenshots.py` after generating the sample pages. It uses the same Playwright installation and accepts the same `--chromium` option.

## Check a backup offline

For a packaged installation, use the [packaged backup check](docs/operations.md#check-a-packaged-backup-offline). The instructions here use the native binary. Use a trusted archive made with [Back up the gateway](docs/operations.md#back-up-the-gateway). It contains private controller and network credentials. Keep the archive and command output out of public reports.

Run this block from the project root and enter the full archive path at the prompt. It extracts a temporary, private copy, checks the saved records and removes the copy on exit. It never starts the router.

```bash
(
  set -eu
  umask 077
  read -r -p 'Full backup path? ' archive
  test -f "$archive"
  gw="$PWD/target/release/matter-gw"
  copy=$(mktemp -d)
  trap 'rm -r -- "$copy"' EXIT
  mkdir -m 700 "$copy/state"
  tar -xzf "$archive" --no-same-owner -C "$copy"
  (
    cd "$copy"
    test ! -e state/native/controller.sock
    test ! -e state/native/countdowns.json
    test ! -e state/access.json
    "$gw" check-state
    "$gw" nodes
    "$gw" rule list
  )
)
```

Compare the saved names, devices and assignments with the inventory at backup time. `check-state` verifies the directory layout, permissions, Thread settings, controller identity and labels. It checks bindings and reports a count for enabled rules. `rule list` also shows paused rules. Expect `nodes` to say the controller is offline.

Only a live check with the matching radio can confirm Thread attachment. For a restore, follow [Move to another Linux host](docs/operations.md#move-to-another-linux-host). Keep the original controller and router stopped when starting the restored installation. Never run two copies of the same controller identity. Create fresh browser and agent access on the destination.

## Running gateway checks

Use an isolated test deployment for changes to access, settings or devices. The following checks use the real [dashboard](docs/dashboard.md) and [agent interface](docs/agents.md). Keep real credentials, setup codes, invites, device identifiers and private labels out of test logs, screenshots and issues.

### Browser and agent sign-in

1. In a separate browser profile, open the dashboard’s `/settings` page. Run `~/.local/bin/matterscout login` on the packaged gateway or `./matter-ai login` for a native build and enter the one-time code. Issuing another code invalidates the previous one. Verify that sign-in returns to Settings and reopening the tab keeps it signed in.
2. In **Settings → Access**, create a test invite. Fetching the public guide should leave the invite unclaimed. Claim it using the [HTTP flow](docs/agents.md#http-exchange), with the private fragment only in the claim header. Use the temporary token for the subsequent HTTP checks, even if a local stdio connection already exists.
3. Choose **Refresh** in Access. Confirm the same entry now shows temporary access. A second claim should return HTTP 401. Perform the rule previews below.
4. Revoke only the test grant. Its next request should return HTTP 401. Sign out from the test browser and check `~/.local/bin/matterscout auth status` or `./matter-ai status` for a native build. The CLI `logout` command signs out every browser.

### Rule previews

Use a test installation with saved [rules](docs/rules.md). A preview should preserve rule versions, enabled states, countdowns and outlet power. Avoid **Save** during these checks.

- **Dashboard.** Confirm that **Rules** opens with summaries visible and JSON folded. Under **Devices and examples**, compare the advertised triggers with the paired devices. Try **Edit JSON → Check syntax** on a saved rule. Check the preview and warnings. Under **New rule**, try a missing quote, an unknown button, a sensor as a power target and a duplicate assignment. Each error should preserve the draft and explain what to correct.
- **MCP discovery.** Call `list_devices` and `list_rules`, then `get_capabilities`. Expect matching `catalog_version` values and schema version 3. If `reconnect_for_named_rules` is true, reconnect the stdio client before validation. A local Codex user can start a fresh `./matter-ai` session.
- **MCP validation.** Preview an existing rule with `validate_rule`, passing `catalog_version`, `id` and `version` alongside `rule`. Expect `valid` to be true and `saved` to be false. For a door and an outlet, check that `opened` and `closed` come from the sensor’s `rule_events`, and `turn_on` and `turn_off` come from the outlet’s `rule_actions`. If motion controls the same outlet, check the warnings for an immediate close and independent motion timer.
- **Unsupported requests.** Ask for a preview of a temperature-triggered power change. The agent should explain that temperature is a reading only and stop without changing files, services or rules. Recheck `list_rules` after all previews. To limit a client to the rule tools, use HTTP without granting it separate terminal or file access.

### Display and notifications

With JavaScript disabled, pause refresh on **Devices** and **Events**. A manual refresh should keep the page paused. Resuming should preserve the selected event filter. Choose a theme in **Settings** and check it across pages, screen widths and system appearance preferences. The default theme in a fresh profile is Amber. Embedded styles and artwork should load without internet access.

[Notification tests](docs/notifications.md) have real effects. Use a dedicated destination that can receive test messages. **Send test** posts to Slack and **Run test** executes the saved handler. Inspect the displayed delivery status. Saving the destination, changing a theme or checking a rule should never send a test message.

## Live acceptance checks

### Bluetooth discovery

With a powered `hci0` adapter, access to the BlueZ system bus and no pairing in progress, run the optional discovery test. It discards advertisements without connecting to an accessory.

```bash
cargo test --locked bluez_scan_smoke -- --ignored
```

### Devices and recovery

Use a dedicated test network and an observable, noncritical load such as a test lamp. Choose only the checks that match the [available hardware](docs/dashboard.md#supported-devices). Keep any other installation of the same controller stopped throughout.

1. **First start.** After following the [installation guide](docs/installation.md), run `~/.local/bin/matterscout status` or `./target/release/matter-gw status` for a native build. Confirm Thread registration, gateway health, expected devices and subscriptions. Battery devices may take longer than a plug to report.
2. **Map.** Open **Thread mesh**. Check that another tab stays responsive during a survey. Compare the diagram and radio table. Each identified device should appear once. Missing measurements should be blank or show a dash. Try a narrow window. Choose **Start live** and allow a minute plus survey time for the timestamp to change. Select **Pause live** and check it stays fixed.
3. **Pairing.** Add an unpaired Matter-over-Thread device with Bluetooth setup. Confirm the progress page survives navigation. Assign a name and room. Pairing alone should create no rules. Check **Details → Preview support report**. Verify the reported IDs and available functions against the device. Compare the downloaded JSON to the preview locally, without posting it.
4. **Inputs.** Tap each remote button and verify one event per completed press with the label in **Details → Button names**. Check both contact transitions before assigning power actions. Use **Read now** on a climate sensor to verify temperature and humidity.
5. **Power.** Test the plug’s dashboard controls, then assigned ON and OFF buttons. Compare the physical lamp with the reported state. With door rules active, stay outside the motion sensor’s view and open then close the door. Check for corresponding ON and OFF reports in **Events** while motion stays clear.
6. **Motion.** Start with the sensor clear. Walk across the lens and leave. Verify ON, then time the configured delay **from the clear report**. Allow time for the final sensor read before OFF. Re-enter during the next countdown to verify cancellation. A manual OFF should also cancel the timer.
7. **Recovery.** Power-cycle the test plug. Confirm it rejoins and responds to a new press without replaying old events. With no pending pairing or countdown, restart the test host. For a configured boot service, check startup before login, USB access and restored devices, labels and rules. Test USB disconnect and reconnect separately during a maintenance window. Make a fresh backup after changing the inventory.

Record which checks you ran and the device models involved. Loopback tests cannot establish physical radio recovery, battery wake times or boot behavior on another host.
