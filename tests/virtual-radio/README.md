# Test the packaged image with virtual Thread radios

Test Thread startup and recovery without USB hardware. GitHub Actions runs this test against the release image on both Linux architectures before publishing. For Matter pairing and rules, use the [accessory simulator](../../TESTING.md#testing-matterscout).

## Requirements

- x86-64 or ARM64 Linux, [rootless Podman](../../docs/installation.md#prepare-the-host), IPv6 and access to `/dev/net/tun`
- Python 3.9+, Bash, GCC/G++ with static libraries, CMake, Ninja, curl, GNU tar and coreutils. Debian 13 build packages include `build-essential`, `cmake`, `ninja-build` and `curl`.

## Run the test

Run as a regular user from the project root. If you already have a trusted local image, use its tag or ID in the second command.

```sh
podman --remote=false build --network=slirp4netns -f Containerfile -t localhost/matterscout:test .
python3 -I tests/virtual-radio/run.py localhost/matterscout:test
```

The first run verifies [three pinned downloads](build.sh) with SHA-256 and builds two OpenThread simulators. Allow several minutes. Downloads, binaries and `build.log` stay in `target/virtual-radio/`.

## Expected results

1. First boot consumes `state/.starting` and creates a Thread network and controller identity.
2. The test downloads an encrypted backup from the dashboard and imports it on a fresh installation with a different radio. It checks that the factory ID changed while the operational address, browser session, network, controller identity and automatic update preference survived the move. A private test socket lets the signed-in owner turn updates on and off without contacting a host service.
3. A replacement container restarts from the restored state. Each boot checks radio health, the neighbor table and a fresh `_matter._tcp` service registration.
4. Startup with empty, unmarked state exits with status 78 and leaves the directory unchanged.

Look for **Passed**. The radios use private loopback with no host ports, USB devices, Bluetooth bus or gateway data shared. The test removes its containers and temporary state on exit.
