//! The native controller's independent Matter fabric. The root signs exactly
//! one intermediate and its private key never goes to disk. Creation requires
//! a fresh installation and the caller's exclusive lock on a private directory.

use std::{
    fs::{self, File, Permissions},
    io::{Read, Write},
    num::NonZeroU8,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use rs_matter::{
    Matter,
    cert::{CertRef, MAX_CERT_TLV_AND_ASN1_LEN, MAX_CERT_TLV_LEN, r#gen::VALID_FOREVER},
    crypto::{
        CSR_MAX_LEN, CanonAeadKey, CanonPkcPublicKey, CanonPkcSecretKey, Crypto, CryptoSensitive,
        Digest, HASH_LEN, Hash, PublicKey, Rng, SecretKey, SigningSecretKey,
    },
    onboard::{
        cac::{IcacGenerator, RcacGenerator},
        noc::NocGenerator,
    },
    tlv::TLVElement,
    utils::epoch::{FIRMWARE_BUILD_MATTER_US, UtcTime},
};
use tempfile::NamedTempFile;

pub(super) const ADMIN: u64 = 1;
pub(super) const FILE_NAME: &str = "identity.bin";
const TEST_VENDOR: u16 = 0xfff1;

// v1 stores three length-prefixed TLV certificates, two canonical private
// keys, the IPK, then SHA-256 over all preceding bytes. The checksum detects
// damage. Confidentiality and access control rely on filesystem permissions.
const MAGIC: &[u8] = b"MGW\x01";
const MAX_RECORD: usize = 2048;

pub(super) struct Identity {
    root: Vec<u8>,
    intermediate: Vec<u8>,
    noc: Vec<u8>,
    issuer_key: CanonPkcSecretKey,
    operational_key: CanonPkcSecretKey,
    ipk: CanonAeadKey,
}

impl Identity {
    pub(super) fn create(dir: &Path, crypto: &impl Crypto) -> Result<Self> {
        let fabric_id = crypto.rand()?.next_u64();
        ensure!(
            (1..u64::MAX).contains(&fabric_id),
            "Invalid random fabric ID"
        );
        let mut root_buf = [0; MAX_CERT_TLV_AND_ASN1_LEN];
        let mut root_gen = RcacGenerator::new(&mut root_buf);
        let (root_key, root) = root_gen.generate(crypto, fabric_id, VALID_FOREVER)?;
        let mut ca_buf = [0; MAX_CERT_TLV_AND_ASN1_LEN];
        let mut ca_gen = IcacGenerator::new(&mut ca_buf);
        let (issuer_key, intermediate) =
            ca_gen.generate(crypto, root_key.reference(), root, VALID_FOREVER)?;
        drop(root_key);

        let mut buf = [0; MAX_CERT_TLV_AND_ASN1_LEN];
        let mut issuer =
            NocGenerator::create(issuer_key.reference(), root, intermediate, &mut buf)?;
        let key = crypto.generate_secret_key()?;
        let mut operational_key = CanonPkcSecretKey::new();
        key.write_canon(&mut operational_key)?;
        let mut csr = [0; CSR_MAX_LEN];
        let noc = issuer.generate(crypto, key.csr(&mut csr)?, ADMIN, &[], VALID_FOREVER)?;
        let mut ipk = CanonAeadKey::new();
        crypto.rand()?.fill_bytes(ipk.access_mut());
        let identity = Self {
            root: root.to_vec(),
            intermediate: intermediate.to_vec(),
            noc: noc.to_vec(),
            issuer_key,
            operational_key,
            ipk,
        };
        identity.validate(crypto)?;
        identity.persist_new(dir, crypto)?;
        Ok(identity)
    }

    fn persist_new(&self, dir: &Path, crypto: &impl Crypto) -> Result<()> {
        let mut buf = CryptoSensitive::<MAX_RECORD>::new();
        let mut out = &mut buf.access_mut()[..];
        out.write_all(MAGIC)?;
        for cert in [&self.root, &self.intermediate, &self.noc] {
            out.write_all(&u16::try_from(cert.len())?.to_be_bytes())?;
            out.write_all(cert)?;
        }
        out.write_all(self.issuer_key.access())?;
        out.write_all(self.operational_key.access())?;
        out.write_all(self.ipk.access())?;
        let len = MAX_RECORD - out.len();
        let record = &buf.access()[..len];
        let mut file = NamedTempFile::new_in(dir)?;
        file.as_file()
            .set_permissions(Permissions::from_mode(0o600))?;
        file.write_all(record)?;
        file.write_all(checksum(crypto, record)?.access())?;
        file.as_file().sync_all()?;
        file.persist_noclobber(dir.join(FILE_NAME))
            .map_err(|err| err.error)
            .context("Creating the native identity without replacing existing credentials")?;
        File::open(dir)?.sync_all()?;
        Ok(())
    }

    pub(super) fn load(dir: &Path, crypto: &impl Crypto) -> Result<Self> {
        let path = dir.join(FILE_NAME);
        let info = fs::symlink_metadata(&path).context("Reading the native identity")?;
        ensure!(info.is_file(), "Expected a regular native identity file");
        let mut file = File::open(path)?;
        let opened = file.metadata()?;
        ensure!(
            info.dev() == opened.dev()
                && info.ino() == opened.ino()
                && opened.mode() & 0o7777 == 0o600,
            "Expected a private native identity file with mode 0600"
        );
        let len = usize::try_from(opened.len())?;
        ensure!(
            (HASH_LEN..=MAX_RECORD).contains(&len),
            "Invalid native identity size"
        );
        let mut buf = CryptoSensitive::<MAX_RECORD>::new();
        let bytes = &mut buf.access_mut()[..len];
        file.read_exact(bytes)?;
        let (record, digest) = bytes.split_at(len - HASH_LEN);
        ensure!(
            checksum(crypto, record)?.access() == digest,
            "Damaged native identity"
        );
        let mut input = record
            .strip_prefix(MAGIC)
            .context("Unknown native identity version")?;
        let mut identity = Self {
            root: read_cert(&mut input)?,
            intermediate: read_cert(&mut input)?,
            noc: read_cert(&mut input)?,
            issuer_key: CanonPkcSecretKey::new(),
            operational_key: CanonPkcSecretKey::new(),
            ipk: CanonAeadKey::new(),
        };
        input.read_exact(identity.issuer_key.access_mut())?;
        input.read_exact(identity.operational_key.access_mut())?;
        input.read_exact(identity.ipk.access_mut())?;
        ensure!(input.is_empty(), "Unexpected trailing identity data");
        identity.validate(crypto)?;
        Ok(identity)
    }

    fn validate(&self, crypto: &impl Crypto) -> Result<()> {
        let root = CertRef::new(TLVElement::new(&self.root));
        let ca = CertRef::new(TLVElement::new(&self.intermediate));
        let noc = CertRef::new(TLVElement::new(&self.noc));
        let mut buf = [0; MAX_CERT_TLV_AND_ASN1_LEN];
        let fabric_id = self.issuer(&mut buf)?.fabric_id();
        ensure!(
            (1..u64::MAX).contains(&fabric_id)
                && noc.get_fabric_id()? == fabric_id
                && noc.get_node_id()? == ADMIN,
            "Inconsistent native controller identity"
        );
        noc.verify_chain_start(crypto, UtcTime::LastKnown(FIRMWARE_BUILD_MATTER_US))
            .add_cert(&ca, &mut buf)?
            .add_cert(&root, &mut buf)?
            .finalise(&mut buf)?;
        for (cert, key) in [(&ca, &self.issuer_key), (&noc, &self.operational_key)] {
            let mut public = CanonPkcPublicKey::new();
            crypto
                .secret_key(key.reference())?
                .pub_key()?
                .write_canon(&mut public)?;
            ensure!(
                cert.pubkey()? == public.access(),
                "Native certificate and key disagree"
            );
        }
        Ok(())
    }

    pub(super) fn issuer<'a>(&'a self, buf: &'a mut [u8]) -> Result<NocGenerator<'a>> {
        Ok(NocGenerator::create(
            self.issuer_key.reference(),
            &self.root,
            &self.intermediate,
            buf,
        )?)
    }

    pub(super) fn install(&self, matter: &Matter<'_>, crypto: &impl Crypto) -> Result<NonZeroU8> {
        ensure!(!matter.has_fabrics(), "Expected an empty native controller");
        Ok(matter.with_state(|state| {
            state
                .fabrics
                .add(
                    crypto,
                    self.operational_key.reference(),
                    &self.root,
                    &self.noc,
                    &self.intermediate,
                    Some(self.ipk.reference()),
                    TEST_VENDOR,
                    ADMIN,
                )
                .map(|fabric| fabric.fab_idx())
        })?)
    }
}

fn checksum(crypto: &impl Crypto, record: &[u8]) -> Result<Hash> {
    let mut hash = crypto.hash()?;
    hash.update(record)?;
    let mut digest = Hash::new();
    hash.finish(&mut digest)?;
    Ok(digest)
}

fn read_cert(input: &mut &[u8]) -> Result<Vec<u8>> {
    let mut size = [0; 2];
    input.read_exact(&mut size)?;
    let len = usize::from(u16::from_be_bytes(size));
    ensure!(
        (1..=MAX_CERT_TLV_LEN).contains(&len),
        "Invalid certificate length"
    );
    let mut cert = vec![0; len];
    input.read_exact(&mut cert)?;
    Ok(cert)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rs_matter::{
        crypto::{TEST_DAC_PRIVKEY, default_crypto},
        dm::devices::test::{TEST_DEV_ATT, TEST_DEV_COMM, TEST_DEV_DET},
    };

    fn installed_id(identity: &Identity, crypto: &impl Crypto) -> Result<u64> {
        let matter = Matter::new(&TEST_DEV_DET, TEST_DEV_COMM, &TEST_DEV_ATT, 0);
        let idx = identity.install(&matter, crypto)?;
        assert!(identity.install(&matter, crypto).is_err());
        let mut buf = [0; MAX_CERT_TLV_AND_ASN1_LEN];
        let issuer = identity.issuer(&mut buf)?;
        assert!(issuer.icac_id().is_some());
        matter.with_state(|state| {
            let fabric = state.fabrics.fabric(idx)?;
            assert_eq!(fabric.node_id(), ADMIN);
            assert_eq!(fabric.fabric_id(), issuer.fabric_id());
            assert!(fabric.ipk().epoch_key().access() == identity.ipk.access());
            Ok(fabric.compressed_fabric_id())
        })
    }

    #[test]
    fn restarts_with_same_fabric_and_keys() -> Result<()> {
        let dir = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()?;
        let crypto = default_crypto(rand::make_rng::<rand::rngs::StdRng>(), TEST_DAC_PRIVKEY);
        let identity = Identity::create(dir.path(), &crypto)?;
        let path = dir.path().join(FILE_NAME);
        assert_eq!(fs::metadata(&path)?.mode() & 0o7777, 0o600);
        let id = installed_id(&identity, &crypto)?;
        let ipk = identity.ipk.clone();
        drop(identity);
        assert!(Identity::create(dir.path(), &crypto).is_err());
        let loaded = Identity::load(dir.path(), &crypto)?;
        assert_eq!(installed_id(&loaded, &crypto)?, id);
        assert!(ipk.access() == loaded.ipk.access());
        Ok(())
    }

    #[test]
    fn refuses_unsafe_or_corrupt_files_without_replacing_them() -> Result<()> {
        let dir = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()?;
        let crypto = default_crypto(rand::make_rng::<rand::rngs::StdRng>(), TEST_DAC_PRIVKEY);
        let path = dir.path().join(FILE_NAME);
        assert!(Identity::load(dir.path(), &crypto).is_err());
        assert!(!path.exists());
        Identity::create(dir.path(), &crypto)?;
        fs::set_permissions(&path, Permissions::from_mode(0o640))?;
        assert!(Identity::load(dir.path(), &crypto).is_err());
        fs::set_permissions(&path, Permissions::from_mode(0o600))?;

        // Flip one bit of the IPK. It isn't covered by a certificate signature.
        let mut bytes = CryptoSensitive::<MAX_RECORD>::new();
        let len = usize::try_from(fs::metadata(&path)?.len())?;
        let record = &mut bytes.access_mut()[..len];
        File::open(&path)?.read_exact(record)?;
        record[len - HASH_LEN - 1] ^= 1;
        fs::write(&path, record)?;
        assert!(Identity::load(dir.path(), &crypto).is_err());
        fs::write(&path, b"truncated")?;
        assert!(Identity::load(dir.path(), &crypto).is_err());
        assert!(Identity::create(dir.path(), &crypto).is_err());
        assert!(fs::read(&path)? == b"truncated");
        Ok(())
    }
}
