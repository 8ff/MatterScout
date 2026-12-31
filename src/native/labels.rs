//! Private display metadata. Device interviews and inventory refreshes never
//! modify this file, and editing it does not require the controller's lock.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, Permissions},
    io::{ErrorKind, Read, Write},
    marker::PhantomData,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    str::FromStr,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize, de};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

const FILE: &str = "labels.json";
const LIMIT: usize = 256 * 1024;
pub(super) const MAX_BUTTON_NAME: usize = 32;

#[derive(Clone, Default, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Label {
    pub name: String,
    pub room: String,
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        deserialize_with = "unique_labels"
    )]
    pub buttons: BTreeMap<u16, String>,
}

type Labels = BTreeMap<u64, Label>;

#[derive(Debug)]
pub(super) struct StaleLabel;

impl std::fmt::Display for StaleLabel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Device settings changed. Reload the device before editing again.")
    }
}

impl std::error::Error for StaleLabel {}

impl Label {
    // Only this device's editable values participate. A live report or a
    // rename elsewhere must not invalidate an unrelated settings form.
    pub fn revision(&self) -> String {
        let digest = Sha256::digest(serde_json::to_vec(self).expect("device label"));
        format!(
            "{:016x}",
            u64::from_be_bytes(digest[..8].try_into().unwrap())
        )
    }

    pub fn button(&self, ep: u16) -> String {
        self.buttons
            .get(&ep)
            .cloned()
            .unwrap_or_else(|| format!("Button {ep}"))
    }

    fn new(node: u64, name: &str, room: &str, buttons: &BTreeMap<u16, String>) -> Result<Self> {
        ensure!(
            (2..=0xffff_ffef_ffff_ffff).contains(&node),
            "Invalid device ID"
        );
        let mut label = Self {
            name: clean(name, "Name", 64)?,
            room: clean(room, "Room", 48)?,
            buttons: BTreeMap::new(),
        };
        let mut seen = BTreeSet::new();
        for (&ep, text) in buttons {
            ensure!((1..u16::MAX).contains(&ep), "Invalid button endpoint");
            let name = clean(text, "Button name", MAX_BUTTON_NAME)?;
            if name.is_empty() {
                continue;
            }
            // Preserve spelling for the editor. Reserve every default name so
            // clearing a label or discovering a new button is always safe.
            // HTML collapses repeated spaces, so "Button  2" would also
            // look like the default second button on the event page.
            let folded = name
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase();
            ensure!(
                !folded
                    .strip_prefix("button ")
                    .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit())),
                "Leave a button name blank to use its default number."
            );
            ensure!(
                seen.insert(folded),
                "Choose a different name for each button."
            );
            label.buttons.insert(ep, name);
        }
        Ok(label)
    }
}

fn clean(text: &str, field: &str, max: usize) -> Result<String> {
    ensure!(
        !text.chars().any(|c| c.is_control()
            || matches!(c,
            '\u{061c}' | '\u{200b}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2066}'..='\u{206f}' | '\u{feff}')),
        "{field} contains a control or directional formatting character"
    );
    let text = text.trim();
    ensure!(
        text.chars().count() <= max,
        "{field} exceeds {max} characters"
    );
    Ok(text.into())
}

pub(super) fn list() -> Result<BTreeMap<u64, Label>> {
    load(Path::new("state/native"))
}

#[cfg(test)]
pub(super) fn update(node: u64, name: &str, room: &str) -> Result<()> {
    update_with_buttons(node, name, room, &BTreeMap::new())
}

#[cfg(test)]
pub(super) fn update_with_buttons(
    node: u64,
    name: &str,
    room: &str,
    buttons: &BTreeMap<u16, String>,
) -> Result<()> {
    save_with_buttons(Path::new("state/native"), node, name, room, buttons)
}

pub(super) fn update_checked(
    node: u64,
    name: &str,
    room: &str,
    buttons: &BTreeMap<u16, String>,
    revision: Option<&str>,
) -> Result<()> {
    save_checked(
        Path::new("state/native"),
        node,
        name,
        room,
        buttons,
        revision,
    )
}

fn check_dir(dir: &Path) -> Result<()> {
    let root = dir
        .parent()
        .context("Missing state directory")?
        .symlink_metadata()?;
    let native = dir.symlink_metadata()?;
    ensure!(
        root.is_dir()
            && native.is_dir()
            && root.uid() == native.uid()
            && (root.mode() | native.mode()) & 0o077 == 0,
        "Expected private state and native directories"
    );
    Ok(())
}

fn private_file(path: &Path) -> Result<()> {
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_file() && meta.nlink() == 1 && meta.mode() & 0o7777 == 0o600,
        "Expected a private label file with mode 0600"
    );
    Ok(())
}

// BTreeMap's ordinary deserializer silently discards duplicate keys. Check
// both device and button maps without first collecting into a JSON value.
fn unique_labels<'de, D, K, V>(decoder: D) -> Result<BTreeMap<K, V>, D::Error>
where
    D: de::Deserializer<'de>,
    K: Ord + FromStr + ToString,
    V: Deserialize<'de>,
{
    decoder.deserialize_map(UniqueLabels(PhantomData))
}

struct UniqueLabels<K, V>(PhantomData<(K, V)>);

impl<'de, K, V> de::Visitor<'de> for UniqueLabels<K, V>
where
    K: Ord + FromStr + ToString,
    V: Deserialize<'de>,
{
    type Value = BTreeMap<K, V>;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("one label per device or button")
    }

    fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut labels = BTreeMap::new();
        while let Some((key, label)) = map.next_entry::<String, V>()? {
            let id = key
                .parse::<K>()
                .map_err(|_| de::Error::custom("Invalid label ID"))?;
            if key != id.to_string() || labels.insert(id, label).is_some() {
                return Err(de::Error::custom("Noncanonical or duplicate label ID"));
            }
        }
        Ok(labels)
    }
}

pub(super) fn load(dir: &Path) -> Result<Labels> {
    let path = dir.join(FILE);
    match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Labels::new()),
        meta => meta?,
    };
    check_dir(dir)?;
    private_file(&path)?;
    let mut data = Vec::new();
    File::open(path)?
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut data)?;
    ensure!(data.len() <= LIMIT, "Device label file too large");
    let mut decoder = serde_json::Deserializer::from_slice(&data);
    let labels: Labels = unique_labels(&mut decoder).context("Invalid device labels")?;
    decoder.end()?;
    for (&node, label) in &labels {
        ensure!(
            *label != Label::default()
                && *label == Label::new(node, &label.name, &label.room, &label.buttons)?,
            "Invalid saved label for device {node}"
        );
    }
    Ok(labels)
}

#[cfg(test)]
fn save_with_buttons(
    dir: &Path,
    node: u64,
    name: &str,
    room: &str,
    edits: &BTreeMap<u16, String>,
) -> Result<()> {
    let revision = load(dir)?.remove(&node).unwrap_or_default().revision();
    save_checked(dir, node, name, room, edits, Some(&revision))
}

fn save_checked(
    dir: &Path,
    node: u64,
    name: &str,
    room: &str,
    edits: &BTreeMap<u16, String>,
    revision: Option<&str>,
) -> Result<()> {
    check_dir(dir)?;
    // This stable inode survives replacement of labels.json. Store already
    // holds the directory lock for the lifetime of the gateway.
    let lock_path = dir.join(".labels.lock");
    let lock = match File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&lock_path)
    {
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            private_file(&lock_path)?;
            File::open(lock_path)?
        }
        result => result?,
    };
    lock.lock()?;
    let mut labels = load(dir)?;
    let current = labels.get(&node).cloned().unwrap_or_default();
    // Check while holding the same lock used for the merge and atomic save.
    // Legacy name-and-room forms cannot submit or overwrite custom buttons.
    ensure!(
        match revision {
            Some(seen) => seen == current.revision(),
            None => current.buttons.is_empty() && edits.is_empty(),
        },
        StaleLabel
    );
    // Omission preserves a button. A blank restores its numbered default.
    let mut buttons = current.buttons;
    buttons.extend(edits.clone());
    let next = Label::new(node, name, room, &buttons)?;
    if next == Label::default() {
        if labels.remove(&node).is_none() {
            return Ok(());
        }
    } else {
        labels.insert(node, next);
    }
    let bytes = serde_json::to_vec_pretty(&labels)?;
    ensure!(bytes.len() < LIMIT, "Device label file too large");
    let mut tmp = NamedTempFile::new_in(dir)?;
    tmp.as_file()
        .set_permissions(Permissions::from_mode(0o600))?;
    tmp.write_all(&bytes)?;
    tmp.write_all(b"\n")?;
    tmp.as_file().sync_all()?;
    tmp.persist(dir.join(FILE)).map_err(|e| e.error)?;
    File::open(dir)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    fn save(dir: &Path, node: u64, name: &str, room: &str) -> Result<()> {
        save_with_buttons(dir, node, name, room, &BTreeMap::new())
    }

    fn fixture() -> Result<tempfile::TempDir> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("native");
        fs::create_dir(&dir)?;
        for path in [root.path(), &dir] {
            fs::set_permissions(path, Permissions::from_mode(0o700))?;
        }
        Ok(root)
    }

    #[test]
    fn local_names_and_rooms_can_be_cleared_independently() -> Result<()> {
        let root = fixture()?;
        let dir = root.path().join("native");
        assert!(load(&dir)?.is_empty());
        save(&dir, 3, "  夜灯 🌙 ", " Küche  ")?;
        assert_eq!(
            load(&dir)?[&3],
            Label {
                name: "夜灯 🌙".into(),
                room: "Küche".into(),
                ..Default::default()
            }
        );
        private_file(&dir.join(FILE))?;
        save(&dir, 3, " ", "Küche")?;
        assert!(load(&dir)?[&3].name.is_empty());
        save(&dir, 3, &"灯".repeat(64), "")?;
        assert!(load(&dir)?[&3].room.is_empty());
        save(&dir, 3, " ", "")?;
        assert!(load(&dir)?.is_empty());
        Ok(())
    }

    #[test]
    fn numbered_defaults_survive_renames_and_partial_button_edits() -> Result<()> {
        let root = fixture()?;
        let dir = root.path().join("native");
        let file = dir.join(FILE);
        save(&dir, 3, "Closet", "")?;
        assert!(!fs::read_to_string(&file)?.contains("buttons"));
        assert_eq!(load(&dir)?[&3].button(1), "Button 1");
        let edit = |buttons| save_with_buttons(&dir, 3, "", "", &buttons);
        edit(BTreeMap::from([
            (1, "  OFF  ".into()),
            (2, " On 🌙 ".into()),
        ]))?;
        save(&dir, 3, "New switch name", "Hall")?;
        let saved = load(&dir)?;
        assert_eq!(saved[&3].name, "New switch name");
        assert_eq!(saved[&3].button(1), "OFF");
        assert_eq!(saved[&3].button(2), "On 🌙");
        assert_eq!(saved[&3].button(4), "Button 4");
        edit(BTreeMap::from([(1, " ".into())]))?;
        let saved = load(&dir)?;
        assert_eq!(saved[&3].button(1), "Button 1");
        assert_eq!(saved[&3].button(2), "On 🌙");
        edit(BTreeMap::from([(2, "".into())]))?;
        assert!(load(&dir)?.is_empty());
        Ok(())
    }

    #[test]
    fn reject_colliding_or_invalid_button_names_without_partial_writes() -> Result<()> {
        let root = fixture()?;
        let dir = root.path().join("native");
        let file = dir.join(FILE);
        let edit = |buttons| save_with_buttons(&dir, 3, "Switch", "Hall", &buttons);
        edit(BTreeMap::from([(1, "OFF".into()), (2, "ON".into())]))?;
        let before = fs::read(&file)?;
        for (ep, label) in [
            (0, "Zero"),
            (u16::MAX, "Invalid"),
            (1, "  ON  "),
            (2, "off"),
            (1, "Button 2"),
            (2, "button 3"),
            (1, "Button  2"),
            (1, "Bad\n"),
            (1, "A\u{202e}B"),
            (1, &"長".repeat(MAX_BUTTON_NAME + 1)),
        ] {
            let edited = BTreeMap::from([(ep, label.to_owned())]);
            assert!(save_with_buttons(&dir, 3, "Other", "Kitchen", &edited).is_err());
            assert_eq!(fs::read(&file)?, before);
        }
        edit(BTreeMap::from([(1, "ON".into()), (2, "OFF".into())]))?;
        assert_eq!(load(&dir)?[&3].button(1), "ON");
        edit(BTreeMap::from([(1, "長".repeat(MAX_BUTTON_NAME))]))?;
        assert_eq!(load(&dir)?[&3].button(1), "長".repeat(MAX_BUTTON_NAME));
        Ok(())
    }

    #[test]
    fn stale_room_edit_cannot_restore_old_button_names() -> Result<()> {
        let root = fixture()?;
        let dir = root.path().join("native");
        let old = BTreeMap::from([(1, "OFF".into()), (2, "ON".into())]);
        let new = BTreeMap::from([(1, "Down".into()), (2, "Up".into())]);
        save_with_buttons(&dir, 3, "Remote", "Closet", &old)?;
        let first = load(&dir)?[&3].revision();
        assert_eq!(first.len(), 16);
        assert!(
            first
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        );
        save(&dir, 4, "Lamp", "Hall")?;
        assert_eq!(load(&dir)?[&3].revision(), first);
        save_checked(&dir, 3, "Remote", "Closet", &new, Some(&first))?;
        let before = fs::read(dir.join(FILE))?;
        let second = load(&dir)?[&3].revision();
        assert_ne!(second, first);
        let stale = save_checked(&dir, 3, "Remote", "Hall", &old, Some(&first));
        assert!(stale.unwrap_err().is::<StaleLabel>());
        assert_eq!(fs::read(dir.join(FILE))?, before);
        save_checked(&dir, 3, "Remote", "Hall", &new, Some(&second))?;
        let saved = load(&dir)?;
        assert_eq!(saved[&3].buttons, new);
        assert_eq!(saved[&3].room, "Hall");
        assert_ne!(saved[&3].revision(), second);
        Ok(())
    }

    #[test]
    fn legacy_forms_work_only_without_button_fields_or_existing_custom_names() -> Result<()> {
        let root = fixture()?;
        let dir = root.path().join("native");
        let empty = BTreeMap::new();
        let named = BTreeMap::from([(1, "OFF".into())]);
        let legacy = |buttons| save_checked(&dir, 3, "Remote", "Hall", buttons, None);
        legacy(&empty)?;
        assert_eq!(load(&dir)?[&3].name, "Remote");
        assert!(legacy(&named).unwrap_err().is::<StaleLabel>());
        save_with_buttons(&dir, 3, "Remote", "Office", &named)?;
        let before = fs::read(dir.join(FILE))?;
        assert!(legacy(&empty).unwrap_err().is::<StaleLabel>());
        assert_eq!(fs::read(dir.join(FILE))?, before);
        Ok(())
    }

    #[test]
    fn only_one_concurrent_edit_can_use_a_given_label_revision() -> Result<()> {
        let root = fixture()?;
        let dir = root.path().join("native");
        let revision = Label::default().revision();
        let barrier = std::sync::Barrier::new(4);
        let update = |ep| {
            let buttons = BTreeMap::from([(ep, format!("Scene {ep}"))]);
            barrier.wait();
            save_checked(&dir, 3, "Remote", "", &buttons, Some(&revision))
        };
        let results = std::thread::scope(|scope| {
            let workers: Vec<_> = (1..=4).map(|ep| scope.spawn(move || update(ep))).collect();
            workers
                .into_iter()
                .map(|w| w.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        for error in results.into_iter().filter_map(Result::err) {
            assert!(error.is::<StaleLabel>());
        }
        assert_eq!(load(&dir)?[&3].buttons.len(), 1);
        Ok(())
    }

    #[test]
    fn concurrent_edits_preserve_other_nodes_while_store_is_locked() -> Result<()> {
        let root = fixture()?;
        let dir = root.path().join("native");
        let store = File::open(&dir)?;
        store.try_lock()?;
        std::thread::scope(|scope| {
            for id in 2..10 {
                let path = &dir;
                scope.spawn(move || save(path, id, &format!("Light {id}"), "Hall").unwrap());
            }
        });
        let labels = load(&dir)?;
        assert_eq!(labels.len(), 8);
        for id in 2..10 {
            assert_eq!(labels[&id].name, format!("Light {id}"));
        }
        Ok(())
    }

    #[test]
    fn invalid_edits_and_corrupt_files_leave_saved_bytes_alone() -> Result<()> {
        let root = fixture()?;
        let dir = root.path().join("native");
        let file = dir.join(FILE);
        save(&dir, 3, "Lamp", "Desk")?;
        let before = fs::read(&file)?;
        for (name, room) in [
            ("Name\n", ""),
            ("", "a\u{202e}z"),
            ("\u{2066}", ""),
            (&"é".repeat(65), ""),
            ("", &"地".repeat(49)),
        ] {
            assert!(save(&dir, 3, name, room).is_err());
            assert_eq!(fs::read(&file)?, before);
        }
        for data in [
            "{",
            "{} trailing",
            r#"{"3":{"name":"One","room":""},"3":{"name":"Two","room":""}}"#,
            r#"{"3":{"name":"\u202a","room":"Hall"}}"#,
            r#"{"3":{"name":"One","room":"","future":true}}"#,
            r#"{"3":{"name":"One","room":"","buttons":{"1":"Top","1":"Bottom"}}}"#,
            r#"{"3":{"name":"One","room":"","buttons":{"01":"Top"}}}"#,
            r#"{"3":{"name":"One","room":"","buttons":{"0":"Top"}}}"#,
            r#"{"3":{"name":"One","room":"","buttons":{"1":""}}}"#,
            r#"{"3":{"name":"One","room":"","buttons":{"1":" TOP "}}}"#,
            r#"{"3":{"name":"One","room":"","buttons":{"1":"Top","2":"Top"}}}"#,
            r#"{"3":{"name":"One","room":"","buttons":null}}"#,
            r#"{"3":{"name":"One","room":"","buttons":[]}}"#,
        ] {
            fs::write(&file, data)?;
            assert!(save(&dir, 4, "Other", "").is_err());
            assert_eq!(fs::read_to_string(&file)?, data);
        }
        fs::remove_file(&file)?;
        symlink("missing", &file)?;
        assert!(save(&dir, 3, "Lamp", "").is_err());
        assert!(file.is_symlink());
        Ok(())
    }
}
