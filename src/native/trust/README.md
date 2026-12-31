# Device attestation trust

MatterScout uses [71 public Product Attestation Authority (PAA) certificates](production-paa.json) for offline pairing. The snapshot, checked on **2026-12-28 UTC**, contains 54 roots scoped to a vendor ID and 17 with no vendor ID in the subject. One vendor can have multiple roots. Inclusion does not guarantee support for a device, network transport or cluster.

## Sources and selection

Each certificate in [production-paa.bin](production-paa.bin) is an unchanged DER file from Project CHIP's [production PAA mirror](https://github.com/project-chip/connectedhomeip/tree/8f6d27359df5de799ecdf4ff287028dd1c7a59af/credentials/production/paa-root-certs) at commit `8f6d27359df5de799ecdf4ff287028dd1c7a59af`. The [upstream license](../LICENSE-rs-matter) and [notice](NOTICE-connectedhomeip) accompany the snapshot.

During an upstream check, the [maintenance tool](../../../tools/production_paa.py) matches each certificate's subject and Subject Key Identifier (SKID) against the [CSA MainNet approved root list](https://on.dcl.csa-iot.org/dcl/pki/root-certificates). The approved `DeviceAttestationPKI` record must contain identical DER bytes. The tool uses public HTTPS endpoints without independently verifying ledger consensus. Builds and pairing never contact these endpoints.

The snapshot excludes three of the 74 root key IDs reviewed.

| MainNet entry | Reason |
| --- | --- |
| Matter Certification and Testing CA | Issues certificates for certification declaration signing keys. The [upstream mirror tool](https://github.com/project-chip/connectedhomeip/blob/8f6d27359df5de799ecdf4ff287028dd1c7a59af/credentials/fetch_paa_certs_from_dcl.py) also excludes it from PAAs. |
| Original NXP Matter PAA | The pinned mirror has only a PEM file for this key. [Upstream records a conversion issue](https://github.com/project-chip/connectedhomeip/commit/be99e03980941b961889b5b62b78606a1129cd94). The separate NXP G2 root is included. |
| UEI Development PAA | The issuer identifies itself as a development authority despite its MainNet listing. |

The [original IKEA root](ikea-paa-g1.der) remains a byte-for-byte regression fixture. Its [approved ledger record](https://on.dcl.csa-iot.org/dcl/pki/certificates/MD0xJTAjBgNVBAMMHElLRUEgb2YgU3dlZGVuIE1hdHRlciBQQUEgRzExFDASBgorBgEEAYKifAIBDAQxMTdD/6B:31:8C:FC:E9:99:20:D7:32:8F:5F:43:6D:5E:A3:32:B8:B7:5D:9A) and [mirror source](https://github.com/project-chip/connectedhomeip/blob/8f6d27359df5de799ecdf4ff287028dd1c7a59af/credentials/production/paa-root-certs/dcld_mirror_CN_IKEA_of_Sweden_Matter_PAA_G1_vid_0x117C_1.der) are unchanged.

## Using the snapshot

Records are sorted by SKID. Each contains a 20-byte SKID, a two-byte big-endian DER length and exactly that many DER bytes. The gateway uses the SKID to find the candidate issuer, then verifies the device's certificate chain, profiles, validity, vendor restrictions, signed declaration and session evidence. Pairing fails for unknown issuers.

Production pairing requires an official certification declaration. The gateway verifies it with one of the five [official CSA signing keys in rs-matter 0.5.1](https://github.com/project-chip/rs-matter/blob/v0.5.1/rs-matter-cert/src/attest/cd_keys.rs). Their key IDs and public keys match the [production signing certificates](https://github.com/project-chip/connectedhomeip/tree/8f6d27359df5de799ecdf4ff287028dd1c7a59af/credentials/production/cd-certs) from the pinned Project CHIP commit.

The loopback check uses a separate test policy with the FFF1 example PAA from `matter-commissioning 0.11.0`. It requires the SDK fixture's exact device and intermediate certificates, matching vendor and product IDs and a CSA-signed development declaration. Production pairing never loads the example root.

## Review or reproduce the data

Run these checks from the repository root with Python 3.11 or newer and `cryptography` 42 or newer. The first checks local records, metadata and self-signatures offline. The second also compares the snapshot with both upstream sources. Neither changes the checkout.

```sh
python3 tools/production_paa.py
python3 tools/production_paa.py --upstream
```

From `src/native/trust/`, run `sha256sum production-paa.bin ikea-paa-g1.der` and compare the output with the reviewed digests.

```text
415fe15b16c709d1cea60f2beddc68c4eae3351ff7dce8d726020f5beee482c8  production-paa.bin
c082419ec362c074046763e4eda04fdaacb4439380b8976d2f561a6b7f83eba1  ikea-paa-g1.der
```

**The gateway has no online revocation checks or automatic trust updates.** Review [MainNet roots](https://on.dcl.csa-iot.org/dcl/pki/root-certificates) and [revocation information](https://github.com/project-chip/connectedhomeip/blob/8f6d27359df5de799ecdf4ff287028dd1c7a59af/credentials/generate_revocation_set.py) before deploying a release.

1. Review the proposed upstream commit, licenses, root additions, removals and exclusions. Pin the reviewed commit in the maintenance tool. Keep the production and test policies separate.
2. From the repository root, run `python3 tools/production_paa.py --write` to verify the sources and rebuild the bundle and inventory. Check the diff for changes to issuers, vendor scopes, fingerprints and validity. Investigate MainNet roots missing from the mirror separately.
3. Update the source references, counts, review date and digests here, plus the counts and digest in the [Rust regression test](../attestation.rs). Run both checks above and `cargo test --locked native::attestation`. Rebuild the gateway to deploy the reviewed snapshot.
