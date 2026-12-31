# Third-party notices

MatterScout is an independent project. Product and protocol names identify compatible hardware and software. The [project license](LICENSE) covers MatterScout's own work. Third-party components retain their original licenses.

Local links refer to the source tree. The standalone archive stores the license, notices and dependency inventory in `notices/`. The container image stores them in `/usr/local/share/doc/matterscout/`.

## Code adapted from rs-matter

These files retain attribution to Project CHIP Authors for code adapted from [rs-matter 0.5.1](https://github.com/project-chip/rs-matter/tree/v0.5.1) under the [Apache License 2.0](src/native/LICENSE-rs-matter).

| MatterScout file | Origin and changes |
| --- | --- |
| [accessory.rs](src/native/accessory.rs) | Commissioning test adapted into a controllable loopback accessory. |
| [controller.rs](src/native/controller.rs) | Commissioning and reboot tests adapted for the controller and simulator. |
| [commission.rs](src/native/commission.rs) | Onboarding flow adapted for the handoff from Bluetooth to Thread and for gateway trust checks. |
| [btp_tests.rs](src/native/btp_tests.rs) | Frame exchange from the [Bluetooth transport tests](https://github.com/project-chip/rs-matter/blob/v0.5.1/rs-matter-transport/src/network/btp.rs) adapted for in-memory checks. |

## Device attestation

The [production trust inventory](src/native/trust/production-paa.json) identifies each public certificate by its source filename, key ID and digest. The [trust guide](src/native/trust/README.md) documents the pinned [Project CHIP mirror](https://github.com/project-chip/connectedhomeip/tree/8f6d27359df5de799ecdf4ff287028dd1c7a59af/credentials/production/paa-root-certs), CSA MainNet checks, exclusions and update procedure. The [Apache license](src/native/LICENSE-rs-matter) and [upstream notice](src/native/trust/NOTICE-connectedhomeip) accompany these certificates.

## Rust dependencies

The [notice generator](tools/rust_notices.py) verifies each crate archive for the host platform against [Cargo.lock](Cargo.lock). It collects licenses, nested notices and source credits, grouping crates by normal dependencies, build dependencies and other resolved packages.

Use the native Linux amd64 or arm64 release toolchain and Python 3.11 or newer. After Cargo fetches the crates, the generator runs offline.

```sh
cargo fetch --locked --target "$(rustc -vV | sed -n 's/^host: //p')"
python3 tools/rust_notices.py target/notices/RUST-NOTICES.txt \
  --rust-library --sources target/crate-sources.zip
```

- `RUST-NOTICES.txt` maps packages to shared license texts. If a crate offers Apache 2.0 but omits its workspace license file, the generator supplies the Apache terms. It preserves the QR generator's embedded MIT notice and pairs the listed authors of `cookie-factory` 0.3.3 and `void` 1.0.2 with the MIT terms.
- `COPYRIGHT-library.html` comes from the builder's Rust standard library documentation. Install the matching `rust-docs` component if this file is missing.
- `crate-sources.zip` contains the original crate archives, their checksums and the generated notices.

Review the notices and any changed dependencies before distribution. Include the matching MatterScout source, lockfile, build instructions and crate sources with each binary release.

## Container runtime

The [Containerfile](Containerfile) pins the Linux amd64 and arm64 OpenThread Border Router images by a shared index digest. The installer downloads the base image separately. The [upstream build](https://github.com/openthread/ot-br-posix/blob/7c7c3bb2eba104c0bad46e4aa0522f286504de28/etc/docker/border-router/Dockerfile) identifies the components below. The [runtime notices](deploy/notices/) include one copy of each distinct upstream text.

| Component and source revision | Included texts |
| --- | --- |
| [OTBR 7c7c3bb](https://github.com/openthread/ot-br-posix/tree/7c7c3bb2eba104c0bad46e4aa0522f286504de28) | [License](deploy/notices/LICENSE.ot-br-posix), [notice](deploy/notices/NOTICE.openthread) |
| [OpenThread fa9767c](https://github.com/openthread/openthread/tree/fa9767c48286cbc10dd7560454ee86c4bc753ba7) | [License](deploy/notices/LICENSE.openthread), [notice](deploy/notices/NOTICE.openthread) |
| [Mbed TLS 82e6999](https://github.com/Mbed-TLS/mbedtls/tree/82e69999f91126589a28b70dd75b69fbcabe2711) | [License](deploy/notices/LICENSE.mbedtls) |
| [cJSON cf97c6f](https://github.com/DaveGamble/cJSON/tree/cf97c6f066d81fdbba4ef722cfd327bbbba2365c) and [cpp-httplib 03cf43e](https://github.com/yhirose/cpp-httplib/tree/03cf43ebaa55f27a2778bed870ea3549f7e84e2c) | [cJSON](deploy/notices/LICENSE.cJSON), [cpp-httplib](deploy/notices/LICENSE.cpp-httplib) |
| [s6-overlay 3.2.1.0](https://github.com/just-containers/s6-overlay/tree/v3.2.1.0) and [helpers 0.1.2.0](https://github.com/just-containers/s6-overlay-helpers/tree/v0.1.2.0) | [Overlay](deploy/notices/COPYING.s6-overlay), [helpers](deploy/notices/COPYING.s6-overlay-helpers) |
| [Versions pinned by s6-overlay](https://github.com/just-containers/s6-overlay/blob/v3.2.1.0/conf/versions) | [skalibs, execline, s6, Linux and portable utilities, DNS and networking](deploy/notices/COPYING.skarnet), [s6-rc and s6-linux-init](deploy/notices/COPYING.s6-rc), [BearSSL](deploy/notices/LICENSE.bearssl) |

The [Ubuntu source index](docs/ubuntu-sources.md) links to source packages for the base image. For license terms, see `/usr/share/doc/<package>/copyright` and `/usr/share/common-licenses/` inside the image. The [registry image](https://github.com/8ff/MatterScout/pkgs/container/matterscout) includes the index. Its `org.opencontainers.image.url` label points to the [release](https://github.com/8ff/MatterScout/releases) with the matching MatterScout and crate source archives.

If you redistribute a complete image, review every inherited layer, preserve its notices and make the applicable corresponding source available.

## Optional USB firmware

`matterscout flash` downloads the [Home Assistant Silicon Labs Flasher](https://github.com/home-assistant/addons/tree/master/silabs_flasher) container with [Universal Silicon Labs Flasher](https://github.com/NabuCasa/universal-silabs-flasher). Conversion uses the [SLZB-07 OpenThread RCP 2.4.5.0 build](https://github.com/darkxst/silabs-firmware-builder/blob/d3f417f250b3f9d52fa797c3a5b2ad74d926e693/firmware_builds/slzb-07/ot-rcp-v2.4.5.0-slzb-07-460800.gbl) from darkxst’s firmware builder. Both downloads are separate from the MatterScout release. The [host helper](deploy/flash.py) pins both platform images and the firmware checksum.

## Visual credits

The original dashboard illustrations use SVG and CSS. Palette inspirations include [Dracula](https://draculatheme.com/contribute), [Nord](https://www.nordtheme.com/docs/colors-and-palettes/), [Catppuccin Mocha](https://catppuccin.com/palette/) and [Solarized](https://ethanschoonover.com/solarized/). The cover and social preview use an AI-generated illustration. The dashboard screenshots come from [fictional fixtures](src/native/dashboard/samples.rs).
