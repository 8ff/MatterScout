# Test the packaged image with virtual Thread radios

From the repository root, use a regular account on x86-64 or ARM64 Linux with
[rootless Podman](../../docs/installation.md), IPv6 and `/dev/net/tun`.
Build the candidate once, or substitute a trusted local tag or image ID in
the second command.

```sh
podman build -f Containerfile -t localhost/matterscout:test .
python3 tests/virtual-radio/run.py localhost/matterscout:test
```

The test uses Python 3.9+, Bash, GCC/G++ with static libraries, CMake, Ninja,
curl, GNU tar and coreutils. On Debian 13 the build dependencies include
`build-essential`, `cmake`, `ninja-build` and `curl`. The first run downloads
[three pinned archives](build.sh), checks their SHA-256 digests and builds
OpenThread's radio co-processor and minimal Thread device simulators. Allow a
few minutes. Simulator binaries, downloads and `build.log` stay under
`target/virtual-radio/`.

The first boot consumes the installer's private `state/.starting` marker.
The second container must recover the original Thread dataset and controller
identity. Both boots check dashboard sign-in, the radio health card, the
neighbor table and a fresh `_matter._tcp` registration through the MatterScout
CLI. A final launch must reject empty state without the marker. Test
containers and temporary state are removed on exit.

The radios exchange simulated frames on private loopback. No host ports,
USB devices, Bluetooth bus or existing gateway data are shared. The peer
implements Thread and SRP only. For Matter pairing and rule behavior, run
[the accessory simulator](../../docs/installation.md#try-the-simulator).
