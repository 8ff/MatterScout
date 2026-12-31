# Device attestation trust

MatterScout packages [71 public Product Attestation Authority (PAA) certificates](production-paa.json) for offline pairing. The snapshot was checked on **2026-12-28 UTC**. It contains 54 roots scoped to a vendor ID and 17 roots with no vendor ID in their subject. Multiple roots may serve one vendor. A certificate in this list does not guarantee support for a particular device, network transport or cluster.

## Sources and selection

Each certificate in [production-paa.bin](production-paa.bin) is an unchanged DER file from Project CHIP's [production PAA mirror](https://github.com/project-chip/connectedhomeip/tree/8f6d27359df5de799ecdf4ff287028dd1c7a59af/credentials/production/paa-root-certs) at commit `8f6d27359df5de799ecdf4ff287028dd1c7a59af`. The [upstream license](../LICENSE-rs-matter) and [notice](NOTICE-connectedhomeip) accompany the snapshot.

The [maintenance tool](../../../tools/production_paa.py) checks the exact subject and Subject Key Identifier (SKID) against the [CSA MainNet approved root list](https://on.dcl.csa-iot.org/dcl/pki/root-certificates). It then requires the corresponding approved DeviceAttestationPKI root record to contain the very same DER bytes. The tool uses public HTTPS endpoints. It does not independently validate ledger consensus. Neither the build nor device pairing contacts those endpoints.

The review covered 74 distinct root key IDs. Three were excluded explicitly.

| MainNet entry | Reason |
| --- | --- |
| Matter Certification and Testing CA | Issues certificates for certification declaration signing keys. The [upstream mirror tool](https://github.com/project-chip/connectedhomeip/blob/8f6d27359df5de799ecdf4ff287028dd1c7a59af/credentials/fetch_paa_certs_from_dcl.py) also excludes it from PAAs. |
| Original NXP Matter PAA | The pinned mirror has only a PEM file for this key. [Upstream records a conversion issue](https://github.com/project-chip/connectedhomeip/commit/be99e03980941b961889b5b62b78606a1129cd94). The separate NXP G2 root is included. |
| UEI Development PAA | Conservatively excluded because the issuer identifies this as a development authority, despite its MainNet listing. |

The [original IKEA root](ikea-paa-g1.der) remains a byte-for-byte regression fixture. Its [approved ledger record](https://on.dcl.csa-iot.org/dcl/pki/certificates/MD0xJTAjBgNVBAMMHElLRUEgb2YgU3dlZGVuIE1hdHRlciBQQUEgRzExFDASBgorBgEEAYKifAIBDAQxMTdD/6B:31:8C:FC:E9:99:20:D7:32:8F:5F:43:6D:5E:A3:32:B8:B7:5D:9A) and [mirror source](https://github.com/project-chip/connectedhomeip/blob/8f6d27359df5de799ecdf4ff287028dd1c7a59af/credentials/production/paa-root-certs/dcld_mirror_CN_IKEA_of_Sweden_Matter_PAA_G1_vid_0x117C_1.der) are unchanged.

## Using the snapshot

Each binary record contains a 20-byte SKID, a two-byte big-endian DER length and exactly that many DER bytes. Records are ordered by SKID. The key ID locates the candidate issuer. The gateway must still verify the device's chain, certificate profiles, validity, vendor restrictions, signed declaration and session evidence. Unknown issuers fail pairing.

For certification declarations, the gateway uses the five [official CSA signing keys in rs-matter 0.5.1](https://github.com/project-chip/rs-matter/blob/v0.5.1/rs-matter-cert/src/attest/cd_keys.rs). Their key IDs and public keys match the [production signing certificates](https://github.com/project-chip/connectedhomeip/tree/8f6d27359df5de799ecdf4ff287028dd1c7a59af/credentials/production/cd-certs) from the same commit. Production pairing requires an official declaration.

The loopback check uses a separate test policy with the FFF1 example PAA from `matter-commissioning 0.11.0`. It requires the SDK fixture's exact device and intermediate certificates, matching vendor and product IDs and a CSA-signed development declaration. Production pairing never loads the example root.

## Review or reproduce the data

The optional maintenance tool uses Python 3.11+ and `cryptography` 42 or newer. The following commands run from the repository root. The first command checks the local records, their metadata and self-signatures. The second compares both published sources without modifying the checkout.

```sh
python3 tools/production_paa.py
python3 tools/production_paa.py --upstream
```

Compare the SHA-256 digests with the reviewed snapshot.

```text
415fe15b16c709d1cea60f2beddc68c4eae3351ff7dce8d726020f5beee482c8  production-paa.bin
c082419ec362c074046763e4eda04fdaacb4439380b8976d2f561a6b7f83eba1  ikea-paa-g1.der
```

**The gateway has no online revocation checks or automatic trust updates.** A later revocation or retirement cannot change the compiled snapshot. Review [MainNet roots](https://on.dcl.csa-iot.org/dcl/pki/root-certificates) and [revocation information](https://github.com/project-chip/connectedhomeip/blob/8f6d27359df5de799ecdf4ff287028dd1c7a59af/credentials/generate_revocation_set.py) before deploying a release.

1. Review the proposed upstream commit, licenses, root additions, removals and exclusions. Pin the reviewed commit in the maintenance tool. Keep the production and test policies separate.
2. Run `python3 tools/production_paa.py --write` to rebuild both files after the source checks. Inspect the inventory diff for changed issuers, vendor scopes, fingerprints and validity. Investigate unmirrored MainNet roots separately.
3. Update the source references, counts, date and digest here and the corresponding Rust regression checks. Run both checks above and `cargo test --locked native::attestation`. Rebuild the gateway to deploy the reviewed snapshot.
