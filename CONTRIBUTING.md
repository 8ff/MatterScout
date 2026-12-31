# Contributing to MatterScout

A reproducible bug report, a clearer setup step or a report from a new device model can all help. For security issues, [report privately](SECURITY.md#report-an-issue-privately).

## Request device support

Choose **Issues → New issue → Device support request**. Describe the accessory, what works and which control, reading or event you need. Include the model or a public product link if available. You can submit a request even if pairing failed.

For a paired, reachable accessory, you can attach a [support report](docs/dashboard.md#request-support-for-a-device). It can identify the model and firmware. Review the file first because [GitHub uploads attachments immediately](https://docs.github.com/en/get-started/writing-on-github/working-with-advanced-formatting/attaching-files).

## Share diagnostic information safely

Choose **Bug report** for installation problems or a feature that stopped working. Include the shortest steps to reproduce the problem, what you expected and what happened. Mention whether it followed pairing, a restart or a power cycle.

**Issues and pull requests are public.** Review text, diffs, screenshots and attachments before sharing. Omit setup codes, QR labels, serial numbers, network identifiers, household names, agent links, webhooks, full logs, `state/` and backups, including encrypted exports. Use fictional device names and readings.

## Set up a development checkout

Use a fresh Linux checkout separate from any live gateway. The [architecture guide](docs/architecture.md) follows a door opening through to a confirmed plug command. The [testing guide](TESTING.md) covers the simulator, browser tests and optional hardware checks.

For Rust development, install the [build prerequisites](docs/installation.md#build-and-test) and a current stable Rust toolchain. Run the tests from the project root. The default suite needs no radio or running gateway.

```sh
cargo test --locked
```

To test the packaged controller against a simulated accessory, use [rootless Podman](docs/installation.md#prepare-the-host) as a regular user. The container build includes Rust.

```sh
./install.sh --check
```

## Send a change

1. Explain the problem and the expected behavior. Keep the patch focused and include a regression test for bug fixes. For new devices, distinguish verified capabilities from assumptions based on the model name.
2. Preserve saved pairings and rule bindings across upgrades. Document any state format changes and recovery steps. Keep the dashboard usable without JavaScript.
3. Update the relevant [guide](docs/). Use the [fictional dashboard fixtures](TESTING.md#browser-checks) for screenshots. Commit `Cargo.lock` with intentional dependency changes.
4. Run the checks below and note any you skipped. [CI](.github/workflows/ci.yml) also runs timed tests, builds an optimized binary and checks browser layouts.

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --document-private-items
cargo test --locked
cargo run --locked -- check
```

Before committing, review `git diff --cached` and run the [public source checks](TESTING.md#check-the-public-source-tree) on the staged files.

Submit only work you can share under [GPL-3.0-or-later](README.md#license). Preserve upstream attribution and update [third-party notices](THIRD_PARTY.md) when adapting code.
