//! Check the pinned OpenThread POSIX settings format before accepting a
//! backup. Preserve the complete files, including records we don't interpret.
//! No network material, filenames or radio IDs belong in diagnostics.
use super::*;
use rs_matter::dm::networks::wireless::ThreadTLV;

const INCOMPLETE: &str =
    "Expected one complete Thread network. Check the source gateway and its backup.";

// A service registration or a file containing only the radio's other
// settings is insufficient. Require a complete set of network identifiers
// and credentials from one Active Operational Dataset.
fn dataset(bytes: &[u8]) -> Option<Vec<(u8, &[u8])>> {
    if bytes.len() > 254 {
        return None;
    }
    let mut fields = ThreadTLV::new(bytes).collect::<Vec<_>>();
    if fields.iter().map(|(_, b)| 2 + b.len()).sum::<usize>() != bytes.len() {
        return None;
    }
    fields.sort_unstable_by_key(|(tag, _)| *tag);
    if fields.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return None;
    }
    for (tag, length) in [(0, 3), (1, 2), (2, 8), (5, 16), (7, 8), (14, 8)] {
        let mut found = fields.iter().filter(|(kind, _)| *kind == tag);
        if found.next()?.1.len() != length || found.next().is_some() {
            return None;
        }
    }
    let mut names = fields.iter().filter(|(tag, _)| *tag == 3);
    if !(1..=16).contains(&names.next()?.1.len()) || names.next().is_some() {
        return None;
    }
    Some(fields)
}

fn saved_network(mut records: &[u8]) -> Option<&[u8]> {
    let mut found = None;
    // Both supported Linux architectures store the 16-bit key and length
    // little-endian. Other settings files may use key 1 for unrelated data.
    while !records.is_empty() {
        let (header, rest) = records.split_at_checked(4)?;
        let key = u16::from_le_bytes([header[0], header[1]]);
        let len = u16::from_le_bytes([header[2], header[3]]);
        let (value, next) = rest.split_at_checked(usize::from(len))?;
        if key == 1 && found.replace(value).is_some() {
            return None;
        }
        records = next;
    }
    found
}

pub(super) fn fingerprint(data: &[u8]) -> Result<[u8; 32]> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for (tag, bytes) in dataset(data).context(INCOMPLETE)? {
        hash.update([tag, bytes.len() as u8]);
        hash.update(bytes);
    }
    Ok(hash.finalize().into())
}

pub(super) fn settings(files: &[Item]) -> Result<(&Item, [u8; 32])> {
    let mut saved = files
        .iter()
        .filter(|file| file.name.starts_with("otbr/thread/"));
    let file = saved.next().context(INCOMPLETE)?;
    ensure!(saved.next().is_none(), INCOMPLETE);
    let name = file.name.trim_start_matches("otbr/thread/");
    ensure!(radio::valid_name(name), INCOMPLETE);
    let data = saved_network(&file.data).context(INCOMPLETE)?;
    Ok((file, fingerprint(data)?))
}

pub(super) fn verify(files: &[Item], active: Option<&[u8]>) -> Result<()> {
    let (_, saved) = settings(files)?;
    if let Some(current) = active {
        ensure!(fingerprint(current)? == saved, INCOMPLETE);
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn sample() -> Vec<u8> {
    // Shape only, with generated filler. Never use a real operational dataset.
    let mut bytes = vec![];
    for (tag, len) in [(0, 3), (1, 2), (2, 8), (3, 7), (5, 16), (7, 8), (14, 8)] {
        bytes.extend([tag, len]);
        bytes.extend(std::iter::repeat_n(tag, usize::from(len)));
    }
    let mut record = vec![1, 0, bytes.len() as u8, 0];
    record.extend(bytes);
    record
}

#[cfg(test)]
#[test]
fn requires_a_complete_matching_network() {
    let contains_network = |records: &[u8], active: Option<&[u8]>| {
        saved_network(records)
            .and_then(dataset)
            .is_some_and(|saved| {
                active.is_none_or(|data| dataset(data).is_some_and(|current| saved == current))
            })
    };
    let bytes = sample();
    let data = &bytes[4..];
    assert!(contains_network(&bytes, Some(data)));
    assert!(!contains_network(&bytes[..bytes.len() - 1], None));
    assert!(!contains_network(&bytes[4..], None));
    assert!(!contains_network(&[1, 0, 1, 0, 42], None));
    assert!(!contains_network(&bytes.repeat(2), None));
    let mut other = data.to_vec();
    other[2] ^= 1;
    assert!(!contains_network(&bytes, Some(&other)));
}
