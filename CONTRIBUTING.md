# Contributing to MatterScout

Start with a small, reproducible example. A failing test against the simulator, a clearer pairing step or a report from a new device model is useful even without a code change.

MatterScout uses [GPL-3.0-or-later](README.md#license). Please only submit work you have permission to share under these terms. Preserve upstream attribution and update [third-party notices](THIRD_PARTY.md) when adapting code.

## Request device support

In this repository, choose **Issues → New issue → Device support request**. Describe the accessory, what works today and which control, reading or event you need. A public model name or product page, firmware version, MatterScout version and Linux distribution can help. You can submit the request even if pairing failed.

If the device is paired and reachable, you can include a [redacted device support report](docs/dashboard.md#request-support-for-a-device). This works even when MatterScout has no controls or readings for the device.

1. Sign in to the dashboard. On **Devices**, open **Details** for that accessory and select **Preview support report**.
2. Review the preview. It lists numeric vendor, product, device type, cluster, attribute and command IDs, along with version information. It omits private names, serial numbers, setup codes and live readings. The report can still identify the product model.
3. Choose **Download JSON** to save `matterscout-device-report.json` locally. MatterScout sends nothing to GitHub.
4. Review the file **before** dragging it into the issue’s report field. [GitHub uploads attachments immediately](https://docs.github.com/en/get-started/writing-on-github/working-with-advanced-formatting/attaching-files). If you prefer to keep the report private, skip the attachment.

Choose **Bug report** for installation problems or a feature that stopped working. Follow [Security](SECURITY.md) for private reports.

## Set up a development checkout

Use a fresh checkout on Linux, separate from any gateway controlling real devices. Run the following commands from the project root. Both paths work without a radio, a cloud account or a running gateway.

**To check the container**, use [rootless Podman](docs/installation.md) as a regular user. The container build includes Rust, so you can try the simulator without installing Rust on the host.

```sh
./install.sh --check
```

**To develop the Rust code**, use a current stable Rust toolchain and the [build prerequisites](docs/installation.md). These checks run directly on the host and require no Podman installation.

```sh
cargo test --locked
cargo run --locked -- check
```

The [architecture guide](docs/architecture.md) follows a door opening through the controller to a confirmed plug command. The [testing guide](TESTING.md) covers focused tests, real-time recovery, browser checks and optional hardware testing.

## Send a change

1. Describe the behavior you want to change. Include a short example of what happens today and what you expect.
2. Keep the patch focused. Add a regression test when fixing a bug. For a new accessory, distinguish verified device capabilities from assumptions based on its name.
3. Update the relevant guide in [docs](docs/). Use fictional names and readings for examples. The [screenshot workflow](TESTING.md#browser-checks) uses generated pages with JavaScript disabled.
4. Run the checks below from the project root and describe any checks you could not run. The [CI workflow](.github/workflows/ci.yml) adds timed tests, an optimized build and browser layout checks.

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --document-private-items
cargo test --locked
cargo run --locked -- check
```

Commit `Cargo.lock` with intentional dependency changes. Before pushing, review `git diff --cached` and run the [public source checks](TESTING.md#check-the-public-source-tree) on the staged files. Keep browser features usable without JavaScript and preserve saved pairings and rule bindings across upgrades. Mention any state-format changes and how to recover a previous installation.

## Share diagnostic information safely

For a bug, include the shortest reproduction you can give. Describe whether it occurs on initial pairing, after a restart or after a power cycle. Include the radio model when relevant.

Review staged changes, screenshots, issue text and attachments before sharing. Leave out setup codes, QR labels, serial numbers, network identifiers, personal device names, agent links, webhooks, full logs, the `state/` directory and all backups. See [Security](SECURITY.md) for private reporting.
