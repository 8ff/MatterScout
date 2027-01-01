# Testing MatterScout

Run the default tests and Matter simulator in a separate Linux checkout with stable Rust, the [build prerequisites](docs/installation.md#build-and-test) and IPv6 loopback. Both commands work without a radio, Bluetooth, Podman or existing gateway data.

```bash
cargo test --locked
cargo run --locked -- check
```

The simulator pairs an accessory, restarts the controller, tests button and motion rules and simulates a power cycle. Look for `Passed  •  temporary controller state removed`.

The default suite also tests a move. It exports an encrypted backup, removes the source files and restores into an empty directory. The new controller must read and operate the same simulated accessory without pairing again. This test uses the release backup settings and needs about 128 MiB for key derivation.

| Goal | What you need |
| --- | --- |
| [Test a feature](#focused-tests) or [check a release](#release-checks) | Rust and a temporary directory that allows execution |
| [Check the installer and updater](#package-checks) | Linux, Bash, Python and local test fixtures |
| [Review files before publishing](#check-the-public-source-tree) | A Git checkout and Python 3.11+ |
| [Inspect dashboard layouts](#browser-checks) | Generated sample pages and a browser |
| [Check a backup offline](#check-a-backup-offline) | A trusted encrypted backup, its passphrase and the native binary |
| [Test the dashboard and agents](#running-gateway-checks) | An isolated gateway with authorized access |
| [Test pairing, controls and recovery](#live-acceptance-checks) | A dedicated test network, radio and accessories |

## Package checks

Run these tests from a Git checkout as a regular user on x86-64 or ARM64 Linux. They use temporary home directories and mock services. Install Bash, GNU coreutils, diffutils, util-linux, tar, gzip, OpenSSL and Python 3.11+.

```bash
python3 -I tests/docs.py
python3 -I tests/download.py
./tests/installer.sh
./tests/launcher.sh
python3 -I tests/flash.py
python3 -I tests/update.py
```

- The [documentation test](tests/docs.py) checks local links and parses shell and JSON examples without executing them.
- The [download test](tests/download.py) exercises the standalone installer with local releases for both architectures. Pass a compiled binary to test its built-in updater.
- The [installer](tests/installer.sh) and [launcher](tests/launcher.sh) tests cover upgrades, local modifications, missing state, startup failures and recovery.
- The [firmware tests](tests/flash.py) simulate USB selection, confirmation, image validation and verification after flashing. They never open a real serial port.
- The dashboard tests check IP addresses, browser origins, custom ports, local agent access and restart handling. The virtual radio suite signs in on port 5580 and tests the HTTP port 80 address after a restart.
- Automatic update tests cover opt-in, stale submissions, cancellations, retry intervals and rollback. The [updater test](tests/update.py) uses a temporary HTTPS server on loopback to check version selection, redirects, unavailable releases, certificate errors, incomplete downloads and checksum failures.

Run `python3 tools/production_paa.py` to verify the bundled trust data offline. See the [trust guide](src/native/trust/README.md) for dependencies and the optional upstream comparison.

### Container tests

Use [rootless Podman](docs/installation.md#prepare-the-host) to build the image and run the Matter simulator without installing a service. The first build downloads images and Rust dependencies.

```bash
./install.sh --check
```

For the following tests, replace `LOCAL_IMAGE_ID` with the ID of a trusted local MatterScout image.

```bash
python3 -I tests/webui.py podman LOCAL_IMAGE_ID
python3 -I tests/migration.py LOCAL_IMAGE_ID
```

The [dashboard test](tests/webui.py) checks the first visit, sample controls, missing radio and state, and shutdown with Ctrl+C. It uses a temporary loopback port. For Docker, run `python3 -I tests/webui.py docker IMAGE_NAME`. The migration test checks terminal and browser imports with disposable data, including cancellation, incorrect passphrases and refusal to overwrite an existing gateway.

Use the [virtual Thread radio tests](tests/virtual-radio/README.md) to restore a dashboard backup onto a radio with a different hardware ID. The test checks the original Thread network, operational address, controller identity, browser access and service registration after a restart.

### Check the public source tree

Run the checks below from a Git checkout. Only `cargo fetch` needs network access. Run the `--staged` check after staging the files you intend to publish.

```bash
cargo fetch --locked --target "$(rustc -vV | sed -n 's/^host: //p')"
python3 -I tests/public_files.py
python3 -I tests/public_files.py --staged
python3 tools/rust_notices.py target/notices/RUST-NOTICES.txt
```

The [file check](tests/public_files.py) examines the working tree, including new files Git would add. The `--staged` option checks the Git index instead. Both modes reject symlinks, tracked files covered by ignore rules, unexpected paths and common credential patterns. They test exclusions with empty files in a temporary copy and compare the proposed files with Cargo’s package list. Use `--git-only` to skip the Cargo invocation.

For new files, review [Git exclusions](.gitignore) and [Cargo’s include list](Cargo.toml). Keep the [Podman](.containerignore) and [Docker](.dockerignore) build inputs identical. The installer accepts literal paths, Rust files matched by `*.rs` in listed source directories and `src/native/dashboard/*.css`. The [notice generator](THIRD_PARTY.md#rust-dependencies) verifies Linux crate archives against the lockfile.

**Before committing**, review `git diff --cached`, including deleted files and images. **Before pushing**, check the history, tags, authors and committers you plan to share. The checker covers a single snapshot and cannot detect every secret or household detail. Investigate conflicts locally with `git ls-files --cached --ignored --exclude-per-directory=.gitignore`. Keep [private data](SECURITY.md) out of issues and build logs.

### Assemble a local release

Run the [source](#check-the-public-source-tree) and [release](#release-checks) checks from a clean commit. Match the version in `Cargo.toml` to the image label in `Containerfile`. Use an empty output directory.

```bash
./tools/package-linux.sh dist/candidate
(cd dist/candidate && sha256sum --check --strict SHA256SUMS)
python3 -I tests/update.py dist/candidate
```

The [packager](tools/package-linux.sh) checks the Git index, builds for the host architecture with Podman and runs the simulator against the native binary, image and installer. It checks the Ubuntu package inventory and labels the image with the commit. All output stays local. The last command tests an upgrade using the actual installer served over loopback, with mock Podman and systemd.

Before publishing, test installation and recovery on a dedicated machine. Include the [matching sources and notices](THIRD_PARTY.md) with the binaries.

### Publish with GitHub Actions

A push to `main` or a manual run of **Actions → Linux release** rehearses packaging. The [native builds](.github/workflows/package.yml) test the executable, Podman installer, Docker image and updater on separate amd64 and arm64 runners. The [release workflow](.github/workflows/release.yml) compares the source archives and combines the verified files and checksums into a seven-day artifact.

1. Review installation, data format and workflow changes. Update the version in `Cargo.toml`, `Cargo.lock`, the image label and any versioned documentation. Merge to `main` and confirm that [CI](.github/workflows/ci.yml) and the release rehearsal pass on the same commit.
2. **Pushing a matching stable tag publishes a release.** In `8ff/MatterScout`, tag the tested commit as `vMAJOR.MINOR.PATCH` and push that tag alone. The workflow verifies that the commit is on `main`, reruns CI, builds both packages and records build attestations. The publisher uses the built-in GitHub token to create a draft and verify GitHub’s SHA-256 digests before publication.
3. Check [Releases](https://github.com/8ff/MatterScout/releases) for a source ZIP, `SHA256SUMS` and four files per architecture (installer, native archive, OCI image and crate sources). On an older test installation, run `~/.local/bin/matterscout update --check`, [update](docs/operations.md#update-an-installation) and check again.
4. [Publish container](.github/workflows/container.yml) verifies the OCI attestations, combines the images into one index and attests the versioned digest. It rechecks the latest release before publishing `ghcr.io/8ff/matterscout:latest`. Verify that the [package](https://github.com/8ff/MatterScout/pkgs/container/matterscout) is public, both tags resolve to the same digest and the [trial](README.md#try-it-without-hardware) works anonymously on each architecture.

If an upload or digest check fails, inspect the draft before retrying. To retry the container publication for the latest stable release, run **Actions → Publish container** on `main`. Never move a published tag or replace its assets. Restrict tag creation and consider [immutable releases](https://docs.github.com/en/code-security/concepts/supply-chain-security/immutable-releases).

## Release checks

Install `rustfmt` and `clippy` if needed. This sequence stops on the first failure. [CI](.github/workflows/ci.yml) also runs the [browser checks](#browser-checks) on amd64.

```bash
(
  set -eu
  cargo fmt --all -- --check
  cargo clippy --locked --all-targets -- -D warnings
  RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --document-private-items
  cargo test --locked
  cargo test --locked --bin matter-gw native::runner::workflow_tests -- --ignored --test-threads=3
  cargo build --locked --release
  python3 -I tests/download.py target/release/matter-gw
  ./target/release/matter-gw check
)
```

The three timed tests take about 90 seconds in parallel. They check the full motion delay across a subscription heartbeat and recovery after a power loss, with and without a direct read. The shorter `check` command advances the rule engine’s clock. Keep the filter on `--ignored` to skip [Bluetooth discovery](#bluetooth-discovery).

- Open `target/doc/matter_gw/index.html` for the generated Rust documentation, including private modules.
- If temporary scripts fail with permission errors, set `TMPDIR` to a private directory that allows execution.
- On low-memory machines, add `-j 2` to build and test commands. Use `--offline` once dependencies are cached.

### Repeat the simulator

To run 32 cycles in an isolated network namespace, build the release binary first. This check requires unprivileged user namespaces, `unshare`, `ip` from iproute2 and GNU `timeout`.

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

Run one filter at a time, for example `cargo test --locked authoring`.

| Filter | Coverage |
| --- | --- |
| `authoring` | Dashboard and MCP edits over a Unix socket and authenticated HTTP, stable device bindings after renames and stale drafts after button changes |
| `documentation_rule_examples` | Link from the README to the rules guide and previews of the rules, notifications and agent examples against a fictional inventory |
| `native::labels`, `native::dashboard::links` | Duplicate labels, rule summaries, JSON previews, paused rules and stale forms |
| `contact`, `door` | MYGGBETT power actions, notification-only sensors and suppression of initial, duplicate or expired actions |
| `native::runner::workflow_tests` | Button, contact and motion control of a simulated outlet, including countdown cancellation |
| `auth`, `access_tests` | Login codes, browser sessions, agent invites, expiry and revocation |
| `native::settings`, `settings_tests` | Notification channels, forms, script permissions, payloads, timeouts and duplicate delivery using local handlers |
| `native::transfer` | Restored identities, devices, rules, timers, access and handlers, plus rejection of damaged or incomplete backups and existing destinations |

The CLI integration tests use temporary directories. Run them separately to check access management and MCP discovery over standard input and output.

```bash
cargo test --locked --test auth_cli
cargo test --locked --test mcp_stdio
```

## Browser checks

Generate fictional dashboard pages without starting a server.

```bash
MATTER_GW_SAMPLE_PAGES=1 cargo test --locked dashboard_samples
```

Open `target/dashboard-samples/home.html`, `rules.html`, `mesh.html` or `settings.html` in a browser. Navigation and form submissions require a [running test gateway](#running-gateway-checks).

For automated checks, install Playwright in a virtual environment and download the Chromium headless shell.

```bash
python3 -m venv target/layout-check
target/layout-check/bin/python -m pip install --only-binary=:all: playwright==1.66.1
target/layout-check/bin/python -m playwright install --only-shell chromium
target/layout-check/bin/python tests/dashboard_layout.py
```

Look for `0 failed`. With JavaScript disabled, the test checks 25 widths in light and dark system modes. It also checks every sample with panels expanded in all five dashboard themes. It flags clipping, overlapping controls, broken mesh links, text below 14 pixels and contrast below 7:1 on solid backgrounds. It checks the rule editor after each click, exercises navigation at 256 CSS pixels and compares support report downloads with their previews.

- To use an installed Chromium, skip the browser download and append `--chromium /path/to/chromium` to the test command.
- To save phone and desktop previews, append `--widths 390 1440 --screenshots target/screenshots`.
- To regenerate screenshots in `docs/images/`, run `target/layout-check/bin/python tools/screenshots.py` after generating the fictional pages. It also accepts `--chromium`.

For optional Firefox and WebKit checks, reuse the same samples.

```bash
target/layout-check/bin/python -m playwright install firefox webkit
target/layout-check/bin/python tests/dashboard_layout.py --browser firefox
target/layout-check/bin/python tests/dashboard_layout.py --browser webkit
```

To test the [rule workflow](tests/dashboard_flow.py) in a browser, leave port 5580 free. The test starts a temporary demo with sample devices. It creates a rule, edits it both ways, checks the light while the rule is paused and after it resumes, then confirms removal. CI runs this test against the release binary.

```bash
cargo build --locked
target/layout-check/bin/python tests/dashboard_flow.py target/debug/matter-gw
```

## Check a backup offline

Use a trusted, [encrypted MatterScout backup](docs/operations.md#back-up-the-gateway) and the matching native release binary. The backup contains the controller identity, Thread keys, access records, notification settings and any saved handlers. Keep the file and test output private.

If you need a new backup, stop the controller and router first. Choose an unused path outside the installation. Enter a unique passphrase at the hidden prompts and store it separately.

| Installation | Export command |
| --- | --- |
| Managed gateway | `~/.local/bin/matterscout export "$HOME/gateway.tar.age"` |
| Native build, from the gateway’s working directory | `./target/release/matter-gw export "$HOME/gateway.tar.age"` |

Run this Bash block from the development checkout as a regular user. For the standalone download, set `gw="$HOME/.local/bin/matter-gw"` in the block. It imports the age-encrypted file into a private temporary directory, checks the restored state and removes the copy on exit. It never starts the gateway or runs restored handlers.

```bash
(
  set -eu
  umask 077
  read -r -p 'Absolute path to the encrypted backup? ' archive
  [[ $archive = /* && -f $archive ]]
  gw="$PWD/target/release/matter-gw"
  test -x "$gw"
  copy=$(mktemp -d /tmp/matterscout-check.XXXXXXXX)
  trap 'rm -r -- "$copy"' EXIT
  cd -- "$copy"
  "$gw" import "$archive"
  "$gw" check-state
)
```

Look for **Offline check passed**. Compare the paired, pending and labeled device counts with the export summary. The import summary includes paused rules. `check-state` verifies bindings and counts enabled rules only.

Check Thread attachment on the destination with the original or a replacement radio. Follow [Move to another Linux host](docs/operations.md#move-to-another-linux-host) for a permanent restore. Never run two copies of the same controller identity.

## Running gateway checks

Use an isolated gateway with fictional names and dedicated test credentials. Keep setup codes, invites, identifiers and private labels out of logs, screenshots and issues.

### Browser and agent sign-in

1. In a separate browser profile, open `/settings`. Run `~/.local/bin/matterscout login` on the managed gateway or `./matter-ai login` in a source checkout. Only the latest code should work. Verify that sign-in returns to Settings and survives reopening the tab.
2. In **Settings → Access**, create a test invite. Reading the public guide should leave it unclaimed. Follow the [HTTP exchange](docs/agents.md#http-exchange) with the private fragment only in the claim header. Use the temporary token for the HTTP checks below.
3. Refresh **Access**. Verify that the entry shows temporary access and a second claim returns HTTP 401. Complete the [rule previews](#rule-previews) before revoking the test grant.
4. Revoke the grant and confirm that its next request returns HTTP 401. Sign out of the test browser and check `~/.local/bin/matterscout auth status` or `./matter-ai status`. The CLI’s `logout` signs out all browsers.

### Rule previews

Use [test rules](docs/rules.md). Stop at the preview. Confirm that rule versions, enabled states, countdowns and outlet power stay unchanged.

1. In **Rules → New rule**, select an event. Use **Choose action** to set up a response, then select **Preview rule**. Open a saved rule under **Edit rule → Edit event or actions** and verify the existing choices.
2. Check a saved rule under **Edit rule → Edit JSON → Check syntax**. Compare **Devices and examples** with the paired devices. Under **New rule → Write JSON**, try a missing quote, unknown button, invalid power target and duplicate assignment. Each error should preserve the draft and explain the correction.
3. Call `list_devices` and `list_rules`, then `get_capabilities`. Expect matching `catalog_version` values from the two lists and schema version 3. Reconnect the local stdio client before validation if `reconnect_for_named_rules` is true or the tool schema lacks `catalog_version`.
4. Preview an edit with `validate_rule`, passing `catalog_version`, `id` and `version` alongside `rule`. Expect `valid: true` and `saved: false`. Check that `opened` and `closed` appear in the contact sensor’s `rule_events` and `turn_on` and `turn_off` in the outlet’s `rule_actions`. Check for warnings when an immediate close action overlaps a motion timer.
5. Request a preview of a temperature-triggered power change. The agent should explain that temperature is a reading only and leave files, services and rules unchanged. Verify with `list_rules`. To limit the agent to rule tools, grant [HTTP access](docs/agents.md) without separate terminal or filesystem access.

### Display and notifications

With JavaScript disabled, pause refresh on **Devices** and **Events**. Reload the pages and verify that refresh stays paused. Resume refresh and check that the event filter persists. Switch themes in **Settings** and check several pages and screen widths. A fresh browser profile defaults to Amber. Styles and artwork should load offline.

**Notification tests have real effects.** Use dedicated [test destinations](docs/notifications.md). **Send test** posts to Slack and **Run test** executes the saved handler. Check the delivery status. Saving settings or previewing a rule should send nothing.

## Live acceptance checks

### Bluetooth discovery

With a powered `hci0` adapter, BlueZ system bus access and no pairing in progress, run the optional discovery test. It discards advertisements without connecting to an accessory.

```bash
cargo test --locked bluez_scan_smoke -- --ignored
```

### Devices and recovery

Use a dedicated test network and a noncritical load such as a lamp. Select checks for the [available devices](docs/dashboard.md#supported-devices). Keep any other copy of the controller stopped.

1. **Startup** — After [installation](docs/installation.md), run `~/.local/bin/matterscout status` or `./target/release/matter-gw status` for a native build. Confirm Thread registration, gateway health and subscriptions. Allow battery devices time to report.
2. **Map** — Open **Thread mesh**. Check that another tab responds during a survey. Match devices to the radio table, check for duplicates and allow blanks or dashes for missing readings. Try a narrow window. Select **Start live**, allow a minute plus survey time for an update, then **Pause live** and check that the timestamp stays fixed.
3. **Pairing** — Add an unpaired Matter over Thread accessory using Bluetooth. Leave the page and return to check progress. Assign a name and room. Pairing should create no rules. Compare **Details → Preview support report** with the device capabilities and downloaded JSON. Keep the report local.
4. **Inputs** — Confirm one event per completed press with the label from **Details → Button names**. Check both contact transitions before assigning power actions. Use **Read now** to check temperature and humidity.
5. **Power** — Try dashboard controls and assigned buttons. Compare the lamp with the reported state. With door rules active and the motion sensor clear, open and close the door. Verify the corresponding power reports in **Events**.
6. **Motion** — Trigger motion and leave. Confirm the lamp turns on. Time the delay **from the clear report**, allowing for a final sensor read before shutoff. Repeat to verify that new motion or a manual off command cancels the timer.
7. **Recovery** — Power-cycle the plug. Verify that it rejoins, responds to a new press and replays no old events. When no pairing or countdown is pending, restart the host. Check startup before login if enabled, USB access, devices, labels and rules. Test USB reconnection separately during a maintenance window.

Record the checks and device models. [Back up the gateway](docs/operations.md#back-up-the-gateway) after inventory changes.
