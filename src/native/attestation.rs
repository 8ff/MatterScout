//! Authenticate the device on this PASE session before issuing any credentials.
//! Production anchors come from the reviewed, offline Matter PAA snapshot.
//! The simulator has an independent test-only root and certificate type.

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use matter_cert::MatterTime;
use matter_commissioning::{
    Dac, Paa, PaaTrustStore, Pai, extract_attestation_elements_fields, parse_nocsr, verify_chain,
    verify_csr_response, verify_dac_signed_elements,
};
use rs_matter::{
    attest::cd::{CertificationElements, CertificationType, DeviceInfoForAttestation},
    cert::x509::cert::{DacCert, PaaCert, PaiCert},
    crypto::Crypto,
};

const PRODUCTION_PAAS: &[u8] = include_bytes!("trust/production-paa.bin");

// Some PAAs share a subject name. Use the intermediate's authority key ID
// to select exactly one anchor before verifying the chain. Always finish
// parsing the sorted snapshot so a trailing or duplicate record fails closed.
fn anchor<'a>(mut bundle: &'a [u8], key_id: &[u8]) -> Result<&'a [u8]> {
    let mut previous: Option<&[u8]> = None;
    let mut chosen = None;
    while !bundle.is_empty() {
        let (header, body) = bundle
            .split_at_checked(22)
            .context("Incomplete trust record")?;
        let (id, size) = header.split_at(20);
        let len = u16::from_be_bytes(size.try_into()?) as usize;
        ensure!(
            len != 0 && previous.is_none_or(|last| id > last),
            "Invalid production trust inventory"
        );
        let (cert, rest) = body
            .split_at_checked(len)
            .context("Incomplete trust root")?;
        if id == key_id {
            chosen = Some(cert);
        }
        previous = Some(id);
        bundle = rest;
    }
    chosen.context("Device trust root is absent from the production snapshot")
}

/// The IDs must come from Basic Information on the same device. Keep the
/// signed byte strings intact, including their original TLV encodings.
pub(super) struct Evidence<'a> {
    pub vendor_id: u16,
    pub product_id: u16,
    pub dac: &'a [u8],
    pub pai: &'a [u8],
    pub elements: &'a [u8],
    pub signature: &'a [u8],
}

/// Only a successful verification can construct this one-use proof.
pub(super) struct VerifiedDevice {
    challenge: [u8; 16],
    dac_public_key: Vec<u8>,
}

pub(super) fn verify<C: Crypto>(
    crypto: &C,
    challenge: &[u8; 16],
    nonce: &[u8; 32],
    evidence: Evidence<'_>,
) -> Result<VerifiedDevice> {
    ensure!(
        super::production_vendor(evidence.vendor_id),
        "Expected a production Matter vendor ID"
    );
    let intermediate = PaiCert::new(evidence.pai).context("Invalid PAI profile")?;
    let root = anchor(PRODUCTION_PAAS, intermediate.authority_key_id()?)?;
    verify_with_root(
        crypto,
        challenge,
        nonce,
        evidence,
        root,
        CertificationType::Official,
    )
}

/// Only called by the loopback fixture path, after its address check.
/// Pin the exact SDK device as well as the test PAA. A vendor or product
/// ID advertised by a peer must never select this trust policy.
pub(super) fn verify_test<C: Crypto>(
    crypto: &C,
    challenge: &[u8; 16],
    nonce: &[u8; 32],
    evidence: Evidence<'_>,
) -> Result<VerifiedDevice> {
    use rs_matter::{
        attest::DeviceAttestation,
        dm::devices::test::{TEST_DEV_ATT, TEST_PID, TEST_VID},
    };

    ensure!(
        (evidence.vendor_id, evidence.product_id) == (TEST_VID, TEST_PID)
            && evidence.dac == TEST_DEV_ATT.dac()
            && evidence.pai == TEST_DEV_ATT.pai(),
        "Expected the SDK loopback fixture credentials"
    );
    let roots = PaaTrustStore::with_example_device_roots();
    let paa = roots
        .iter()
        .find(|paa| {
            paa.subject_vid()
                .is_some_and(|vid| vid.as_u16() == TEST_VID)
        })
        .context("Missing FFF1 test PAA")?;
    verify_with_root(
        crypto,
        challenge,
        nonce,
        evidence,
        paa.der(),
        CertificationType::DevelopmentAndTest,
    )
}

fn verify_with_root<C: Crypto>(
    crypto: &C,
    challenge: &[u8; 16],
    nonce: &[u8; 32],
    evidence: Evidence<'_>,
    root_der: &[u8],
    expected_type: CertificationType,
) -> Result<VerifiedDevice> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    let at = MatterTime::from_unix_secs(now);
    ensure!(at.to_unix_secs() == now, "Check the gateway clock");

    // Enforce the Matter certificate profiles as well as normal path
    // validation. The latter does not check the trust anchor's lifetime.
    let root = PaaCert::new(root_der).context("Invalid PAA profile")?;
    let intermediate = PaiCert::new(evidence.pai).context("Invalid PAI profile")?;
    let device = DacCert::new(evidence.dac).context("Invalid DAC profile")?;
    ensure!(root.is_valid_at(now)?, "PAA is outside its validity period");
    ensure!(
        root.subject_key_id()? == intermediate.authority_key_id()?
            && intermediate.subject_key_id()? == device.authority_key_id()?,
        "Device does not match the trusted attestation chain"
    );

    // An unscoped PAA can attest devices from several manufacturers.
    // verify_chain enforces any PAA vendor constraint against the PAI and
    // DAC. The signed CD below binds that identity to the retail product,
    // including an explicit alternate DAC origin where present.
    let mut trusted = PaaTrustStore::empty();
    trusted.add(Paa::from_der(root_der)?);
    let pai = Pai::from_der(evidence.pai)?;
    let dac = Dac::from_der(evidence.dac)?;
    let chain =
        verify_chain(&dac, &pai, &trusted, at).context("Invalid device certificate chain")?;
    ensure!(
        expected_type != CertificationType::Official
            || super::production_vendor(chain.vendor_id.as_u16()),
        "Expected a production attestation identity"
    );

    verify_dac_signed_elements(
        evidence.elements,
        challenge,
        &chain.dac_public_key,
        evidence
            .signature
            .try_into()
            .context("Invalid attestation signature length")?,
    )
    .context("Invalid attestation signature for this session")?;
    let fields = extract_attestation_elements_fields(evidence.elements)?;
    ensure!(
        fields.attestation_nonce == *nonce,
        "Attestation nonce mismatch"
    );

    // rs-matter 0.5.1 knows the five CSA production signing keys. Never
    // allow the development signing key, even for the loopback device.
    let cd = CertificationElements::verify(crypto, &fields.certification_declaration, false)
        .context("Invalid CSA certification declaration")?;
    ensure!(
        cd.certification_type == expected_type,
        "Unexpected device certification type"
    );
    cd.validate(&DeviceInfoForAttestation {
        vendor_id: evidence.vendor_id,
        product_id: evidence.product_id,
        dac_vendor_id: chain.vendor_id.as_u16(),
        dac_product_id: chain.product_id.as_u16(),
        pai_vendor_id: pai.subject_vid().as_u16(),
        pai_product_id: pai.subject_pid().map_or(0, |pid| pid.as_u16()),
        paa_skid: root.subject_key_id()?.try_into()?,
    })
    .context("Device identity does not match its certification declaration")?;
    // A declaration can list many products. Bind this unit to its own DAC
    // unless the signed declaration explicitly names an alternate origin.
    ensure!(
        cd.dac_origin_vid_pid_present || chain.product_id.as_u16() == evidence.product_id,
        "Basic Information and device certificate disagree on product ID"
    );

    Ok(VerifiedDevice {
        challenge: *challenge,
        dac_public_key: chain.dac_public_key,
    })
}

impl VerifiedDevice {
    /// Verify both the CSR's own signature and the DAC's proof that it
    /// belongs to this session and this fresh CSR request.
    pub(super) fn verify_csr(
        self,
        nonce: &[u8; 32],
        elements: &[u8],
        signature: &[u8],
    ) -> Result<Vec<u8>> {
        verify_csr_response(
            elements,
            signature
                .try_into()
                .context("Invalid CSR signature length")?,
            nonce,
            &self.challenge,
            &self.dac_public_key,
        )
        .context("Invalid device CSR or attestation proof")?;
        Ok(parse_nocsr(elements)?.csr_der)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rs_matter::{
        attest::DeviceAttestation,
        crypto::{CanonPkcSignature, SigningSecretKey, test_only_crypto},
        dm::devices::test::{TEST_DEV_ATT, TEST_DEV_DET},
        tlv::{TLVTag, TLVWrite},
        utils::storage::WriteBuf,
    };

    const CHALLENGE: [u8; 16] = [1; 16];
    const ATTEST_NONCE: [u8; 32] = [2; 32];
    const CSR_NONCE: [u8; 32] = [3; 32];

    // Reproduce the two device replies using rs-matter's own test DAC,
    // declaration, TLV writer and signer. Both proofs use one PASE challenge.
    fn signed_reply(
        crypto: &impl Crypto,
        payload: &[u8],
        nonce: &[u8; 32],
        attestation: bool,
    ) -> Result<(Vec<u8>, CanonPkcSignature)> {
        let mut buf = [0; 1024];
        let mut writer = WriteBuf::new(&mut buf);
        writer.start_struct(&TLVTag::Anonymous)?;
        writer.str(&TLVTag::Context(1), payload)?;
        writer.str(&TLVTag::Context(2), nonce)?;
        if attestation {
            writer.u32(&TLVTag::Context(3), 0)?;
        }
        writer.end_container()?;
        let elements = writer.as_slice().to_vec();
        writer.copy_from_slice(&CHALLENGE)?;
        let mut sig = CanonPkcSignature::new();
        crypto
            .singleton_singing_secret_key()?
            .sign(writer.as_slice(), &mut sig)?;
        Ok((elements, sig))
    }

    fn evidence<'a>(elements: &'a [u8], signature: &'a [u8]) -> Evidence<'a> {
        Evidence {
            vendor_id: TEST_DEV_DET.vid,
            product_id: TEST_DEV_DET.pid,
            dac: TEST_DEV_ATT.dac(),
            pai: TEST_DEV_ATT.pai(),
            elements,
            signature,
        }
    }

    #[test]
    fn production_inventory_matches_the_reviewed_manifest() -> Result<()> {
        use sha2::{Digest, Sha256};
        use std::fmt::Write;
        fn hex(bytes: &[u8]) -> String {
            let mut result = String::with_capacity(bytes.len() * 2);
            for b in bytes {
                write!(&mut result, "{b:02x}").unwrap();
            }
            result
        }
        let manifest: serde_json::Value =
            serde_json::from_str(include_str!("trust/production-paa.json"))?;
        let digest = hex(&Sha256::digest(PRODUCTION_PAAS));
        assert_eq!(manifest["bundle_sha256"], digest);
        // Update only after reviewing the snapshot as described in trust/README.md.
        assert_eq!(
            digest,
            "415fe15b16c709d1cea60f2beddc68c4eae3351ff7dce8d726020f5beee482c8"
        );
        let mut rest = PRODUCTION_PAAS;
        let mut scoped = 0;
        let mut shared = 0;
        for item in manifest["roots"].as_array().unwrap() {
            let id = &rest[..20];
            let root = anchor(PRODUCTION_PAAS, id)?;
            assert_eq!(item["skid"], hex(id));
            assert_eq!(item["sha256"], hex(&Sha256::digest(root)));
            let certificate = PaaCert::new(root)
                .with_context(|| format!("Invalid PAA profile for {}", item["name"]))?;
            assert_eq!(certificate.subject_key_id()?, id);
            assert!(certificate.not_before_unix()? < certificate.not_after_unix()?);
            let scope = Paa::from_der(root)?.subject_vid();
            if let Some(vendor) = scope {
                let id = vendor.as_u16();
                assert!(super::super::production_vendor(id));
                assert_eq!(certificate.vendor_id()?, id);
                assert_eq!(item["vid"], format!("0x{id:04X}"));
                scoped += 1;
            } else {
                assert!(item["vid"].is_null());
                shared += 1;
            }
            rest = &rest[22 + root.len()..];
        }
        assert!(rest.is_empty());
        assert_eq!((scoped, shared), (54, 17));
        let original = include_bytes!("trust/ikea-paa-g1.der");
        assert_eq!(
            anchor(PRODUCTION_PAAS, PaaCert::new(original)?.subject_key_id()?)?,
            original
        );
        Ok(())
    }

    #[test]
    fn invalid_or_ambiguous_trust_snapshots_do_not_select_an_anchor() {
        let mut record = [0u8; 23];
        record[21] = 1;
        let key = &record[..20];
        assert!(anchor(&record, &[1; 20]).is_err());
        assert!(anchor(&record, &[]).is_err());
        for n in 0..record.len() {
            assert!(anchor(&record[..n], key).is_err());
        }
        assert!(anchor(&[record, record].concat(), key).is_err());
        assert!(anchor(&[record.as_slice(), &[0]].concat(), key).is_err());
        assert!(anchor(&[0; 22], key).is_err());
    }

    #[test]
    fn production_rejects_test_devices_regardless_of_advertised_vendor() -> Result<()> {
        for vid in [0, 0xfff1, 0xfff4, 0xfff5, 0xffff] {
            assert!(!super::super::production_vendor(vid));
        }
        let crypto = test_only_crypto();
        let (elements, sig) = signed_reply(
            &crypto,
            TEST_DEV_ATT.cert_declaration(),
            &ATTEST_NONCE,
            true,
        )?;
        assert!(
            verify(
                &crypto,
                &CHALLENGE,
                &ATTEST_NONCE,
                evidence(&elements, sig.access())
            )
            .is_err()
        );
        for vid in [1, 0x117c, 0x1423, 0xfff0] {
            let mut peer = evidence(&elements, sig.access());
            peer.vendor_id = vid;
            assert!(super::super::production_vendor(vid));
            assert!(verify(&crypto, &CHALLENGE, &ATTEST_NONCE, peer).is_err());
        }
        Ok(())
    }

    #[test]
    fn signed_device_reply_still_requires_a_valid_csa_declaration() -> Result<()> {
        let crypto = test_only_crypto();
        let mut invalid_cd = TEST_DEV_ATT.cert_declaration().to_vec();
        *invalid_cd.last_mut().unwrap() ^= 1;
        let (elements, sig) = signed_reply(&crypto, &invalid_cd, &ATTEST_NONCE, true)?;
        let result = verify_test(
            &crypto,
            &CHALLENGE,
            &ATTEST_NONCE,
            evidence(&elements, sig.access()),
        );
        assert_eq!(
            result.err().unwrap().to_string(),
            "Invalid CSA certification declaration"
        );
        Ok(())
    }

    #[test]
    fn attestation_binds_identity_and_session_before_csr() -> Result<()> {
        let crypto = test_only_crypto();
        let (elements, sig) = signed_reply(
            &crypto,
            TEST_DEV_ATT.cert_declaration(),
            &ATTEST_NONCE,
            true,
        )?;
        let peer = || evidence(&elements, sig.access());
        let authenticate = || verify_test(&crypto, &CHALLENGE, &ATTEST_NONCE, peer());
        let verified = authenticate()?;
        let mut different = peer();
        different.product_id -= 1;
        assert!(verify_test(&crypto, &CHALLENGE, &ATTEST_NONCE, different).is_err());
        let mut different = peer();
        different.dac = different.pai;
        assert!(verify_test(&crypto, &CHALLENGE, &ATTEST_NONCE, different).is_err());
        assert!(verify_test(&crypto, &[0; 16], &ATTEST_NONCE, peer()).is_err());
        assert!(verify_test(&crypto, &CHALLENGE, &CSR_NONCE, peer()).is_err());

        let mut buf = [0; 256];
        let csr = crypto.generate_secret_key()?.csr(&mut buf)?;
        let (request, proof) = signed_reply(&crypto, csr, &CSR_NONCE, false)?;
        assert_eq!(
            verified.verify_csr(&CSR_NONCE, &request, proof.access())?,
            csr
        );
        assert!(
            authenticate()?
                .verify_csr(&ATTEST_NONCE, &request, proof.access())
                .is_err()
        );
        assert!(
            authenticate()?
                .verify_csr(&CSR_NONCE, &request, sig.access())
                .is_err()
        );
        Ok(())
    }
}
