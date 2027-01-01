use super::*;
use rs_matter::crypto::TEST_DAC_PRIVKEY;
use std::os::unix::fs::symlink;

fn private(path: &Path, data: &[u8]) -> Result<()> {
    File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)?
        .write_all(data)?;
    Ok(())
}

fn empty_gateway(root: &Path) -> Result<PathBuf> {
    let state = root.join("state");
    for dir in ["", "native", "otbr", "otbr/thread", "scripts"] {
        let path = state.join(dir);
        fs::create_dir(&path)?;
        fs::set_permissions(path, Permissions::from_mode(0o700))?;
    }
    private(&state.join("otbr/thread/0_abc.data"), &thread::sample())?;
    Ok(state)
}

fn fixture(root: &Path) -> Result<PathBuf> {
    let state = empty_gateway(root)?;
    let crypto = default_crypto(rand::make_rng::<rand::rngs::StdRng>(), TEST_DAC_PRIVKEY);
    Identity::create(&state.join("native"), &crypto)?;
    private(&state.join("native/node-2.json"),br#"{"id":2,"vendor":4476,"product":12,"name":"Sample outlet","paths":["1/6/0"],"device_index":2}"#)?;
    private(&state.join("native/node-3.json"),br#"{"awaiting_interview":{"id":3,"vendor":4476,"product":14,"name":"","paths":[],"pending_index":3}}"#)?;
    private(
        &state.join("native/labels.json"),
        br#"{"2":{"name":"Hall light","room":"Hall"}}"#,
    )?;
    private(&state.join("settings.json"),br#"{
            "script":{"revision":1,"value":"/work/state/scripts/sample","filters":["button"],"paused":false},
            "slack":{"revision":2,"value":"https://hooks.slack.com/services/test/unused/placeholder","filters":["motion","clear"],"paused":true}
        }"#)?;
    private(&state.join("native/node-4.json"),br#"{"id":4,"vendor":4476,"product":15,"name":"Motion","paths":["1/1030/0","2/1030/0"],"device_index":4}"#)?;
    private(
        &state.join("native/node-5.json"),
        br#"{"id":5,"vendor":4476,"product":14,"name":"","paths":[],"pending_index":5}"#,
    )?;

    let target = rules::Target {
        node: 2,
        endpoint: 1,
    };
    let add = |endpoint| {
        rules::change_at(
            &state,
            rules::Change::Create {
                name: format!("Light from sensor {endpoint}"),
                rule: rules::Rule::Motion {
                    sensor: rules::Target { node: 4, endpoint },
                    target,
                    revision: 0,
                    off_delay_secs: 3600,
                },
                notification: None,
            },
            rules::Origin::Dashboard,
            false,
            |_| Ok(()),
        )
    };
    let active = add(1)?.rule;
    let other = add(2)?;
    rules::change_at(
        &state,
        rules::Change::SetEnabled {
            key: other.key(),
            enabled: false,
        },
        rules::Origin::Mcp,
        false,
        |_| Ok(()),
    )?;
    countdown::Journal::open(&state.join("native"), &[active])?
        .remember(&rules::Shutoff::new(target, &[active]))?;
    private(&state.join("scripts/sample"), b"sample program bytes")?;
    fs::set_permissions(state.join("scripts/sample"), Permissions::from_mode(0o700))?;
    fs::create_dir(state.join("scripts/templates"))?;
    fs::set_permissions(
        state.join("scripts/templates"),
        Permissions::from_mode(0o700),
    )?;
    private(
        &state.join("scripts/templates/message.txt"),
        b"Sample message",
    )?;
    private(
        &state.join("scripts/templates").join("a".repeat(202)),
        b"long name",
    )?;
    for path in ["native/controller.sock", "otbr/thread/0_abc-tmp.data"] {
        private(&state.join(path), b"fixture only, must never be exported")?;
    }
    Ok(state)
}

#[test]
fn encrypted_move_reconnects_to_the_same_accessory_without_pairing() -> Result<()> {
    use crate::native::{DEVICE, accessory, boot, socket};
    use async_io::Timer;
    use futures_lite::future::{block_on, or};
    use rs_matter::persist::DirKvBlobStore;
    use std::net::SocketAddr;

    async fn run() -> Result<()> {
        let radio = tempfile::tempdir()?;
        let udp = socket()?;
        let SocketAddr::V6(peer) = udp.get_ref().local_addr()? else {
            anyhow::bail!("Expected an IPv6 loopback peer")
        };
        let (sender, receiver) = async_channel::bounded(4);
        let accessory = async {
            accessory::run(
                udp,
                receiver,
                DirKvBlobStore::new(radio.path().join("accessory")),
            )
            .await?;
            anyhow::bail!("Simulated accessory stopped during migration")
        };
        let controller = async {
            let source = tempfile::tempdir()?;
            let state = empty_gateway(source.path())?;
            boot(peer, &state.join("native"), &sender, false).await?;
            // The fixture uses the SDK's test vendor. Model a normal saved
            // inventory entry for its endpoints without accepting test vendors
            // in production. The fabric above comes from actual commissioning.
            let node = serde_json::json!({
                "id": DEVICE, "vendor": 4476, "product": 12, "name": "Simulated outlet",
                "paths": ["1/6/0", "2/1030/0", "3/1026/0", "4/59/65532"], "device_index": 1
            });
            private(
                &state.join(format!("native/node-{DEVICE}.json")),
                &serde_json::to_vec(&node)?,
            )?;
            let pass = SecretString::from(format!("{:032x}", rand::random::<u128>()));
            let (archive, report, _) = export(&state, pass.clone(), false)?;
            source.close()?;

            let destination = tempfile::tempdir()?;
            let staged = inspect(destination.path(), archive.as_bytes(), pass)?;
            assert_eq!(staged.publish()?, report);
            let restored = destination.path().join("state/native");
            assert_eq!(store::Store::inventory(&restored)?[0].id, DEVICE);
            // Use a fresh controller and socket. The same accessory must
            // authenticate it, report its state and accept power commands.
            boot(peer, &restored, &sender, true).await
        };
        or(accessory, controller).await
    }

    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(|| {
            block_on(or(run(), async {
                Timer::after(Duration::from_secs(240)).await;
                anyhow::bail!("Timed out restoring the simulated gateway")
            }))
        })?
        .join()
        .unwrap()
}

#[test]
fn full_transfer_preserves_inventory_identity_access_timers_and_handlers() -> Result<()> {
    let src = tempfile::tempdir()?;
    let dst = tempfile::tempdir()?;
    let state = fixture(src.path())?;
    let access = auth::Store::new(&state);
    let browser = access.login(&access.challenge()?)?.unwrap();
    let session = auth::cookie_hash(&browser);
    let key = access.create(&session, 0, "Example client")?;
    let login = access.challenge()?;
    crate::native::updates::change(&state, 0, true)?;
    let listen = crate::listen::Config::new(crate::listen::Mode::Local, 8080)?;
    listen.save(&state)?;
    let (full, report) = snapshot(&state)?;
    assert!(report.contains("Automatic updates are on."));
    assert!(report.contains("2 paired, 2 pending, 1 labeled"));
    assert!(report.contains(
        "2 rules (1 paused), 1 timer record, 2 notification channels, 1 browser and 1 agent grant"
    ));
    let archive = pack(&full)?;
    assert!(!archive.windows(12).any(|b| b == b"fixture only"));
    let copy = dst.path().join("state");
    fs::create_dir(&copy)?;
    fs::set_permissions(&copy, Permissions::from_mode(0o700))?;
    assert_eq!(unpack(&archive, &copy, Path::new("/work/state"))?, report);
    assert!(crate::native::updates::read(&copy)?.enabled);
    assert_eq!(crate::listen::Config::read(&copy)?, listen);
    assert!(report.contains("Local only"));
    assert_eq!(collect(&copy)?.len(), full.len());
    for item in &full {
        let path = copy.join(&item.name);
        assert_eq!(
            path.metadata()?.mode() & 0o777,
            if item.executable || item.directory {
                0o700
            } else {
                0o600
            }
        );
        if item.directory {
            continue;
        }
        assert!(fs::read(&path)? == item.data.as_slice());
        if item.name.starts_with("native/node-") {
            assert_eq!(
                path.metadata()?.modified()?.duration_since(UNIX_EPOCH)?,
                item.modified
            );
        }
    }
    let restored = auth::Store::new(&copy);
    assert!(restored.session(&session)?.is_some());
    assert!(restored.authorized(&auth::bearer_hash(&key).unwrap())?);
    assert!(restored.login(&login)?.is_some());
    assert!(restored.login(&login)?.is_none());
    let rules = rules::records(&copy)?;
    assert_eq!(rules, rules::records(&state)?);
    let saved = rules
        .iter()
        .filter(|r| r.enabled)
        .map(|r| r.rule)
        .collect::<Vec<_>>();
    let journal = countdown::Journal::open(&copy.join("native"), &saved)?;
    assert_eq!(journal.pending().next().unwrap().delay(), 3600);
    assert!(fs::read_to_string(copy.join("settings.json"))?.contains(r#""paused":false"#));
    let local = dst.path().join("moved");
    fs::create_dir(&local)?;
    fs::set_permissions(&local, Permissions::from_mode(0o700))?;
    assert_eq!(unpack(&archive, &local, &copy)?, report);
    assert!(
        fs::read_to_string(local.join("settings.json"))?
            .contains(copy.join("scripts/sample").to_str().unwrap())
    );
    Ok(())
}

#[test]
fn invalid_archives_and_a_destination_race_cannot_replace_a_home() -> Result<()> {
    let src = tempfile::tempdir()?;
    let dst = tempfile::tempdir()?;
    let state = fixture(src.path())?;
    let (mut items, _) = snapshot(&state)?;
    let invalid = |bytes: &[u8]| -> Result<()> {
        let temp = tempfile::tempdir_in(dst.path())?;
        assert!(unpack(bytes, temp.path(), Path::new("/work/state")).is_err());
        Ok(())
    };
    let archive = pack(&items)?;
    invalid(&archive[..archive.len() - 1])?;
    let mut extended = archive.clone();
    extended.extend_from_slice(b"unexpected data");
    invalid(&extended)?;
    let mut link = archive.clone();
    let start =
        512 + (tar::Header::from_byte_slice(&link[..512]).size()? as usize).next_multiple_of(512);
    let header = tar::Header::from_byte_slice(&link[start..start + 512]);
    let mut h = header.clone();
    h.set_entry_type(tar::EntryType::Symlink);
    h.set_link_name("another-file")?;
    h.set_cksum();
    link[start..start + 512].copy_from_slice(h.as_bytes());
    invalid(&link)?;
    let identity = items
        .iter_mut()
        .find(|i| i.name == "native/identity.bin")
        .unwrap();
    identity.data[0] ^= 1;
    invalid(&pack(&items)?)?;
    items.retain(|i| i.name != "native/identity.bin");
    invalid(&pack(&items)?)?;
    let target = dst.path().join("state");
    let directory = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(dst.path())?;
    let report = unpack(&archive, directory.path(), &target)?;
    let staged = Staged {
        directory,
        target: target.clone(),
        report,
    };
    fs::create_dir(&target)?;
    private(&target.join("keep"), b"old")?;
    assert!(staged.publish().is_err());
    assert_eq!(fs::read(target.join("keep"))?, b"old");
    assert_eq!(fs::read_dir(dst.path())?.count(), 1);
    Ok(())
}

#[test]
fn export_rejects_unfinished_locked_and_linked_data() -> Result<()> {
    let src = tempfile::tempdir()?;
    let state = fixture(src.path())?;
    let export = || snapshot(&state);
    let file = File::open(&state)?;
    file.try_lock()?;
    assert!(export().is_err());
    drop(file);
    let marker = state.join(".starting");
    fs::create_dir(&marker)?;
    assert!(export().is_err());
    fs::remove_dir(&marker)?;
    let bad = state.join("native/node-6.json");
    symlink("node-2.json", &bad)?;
    assert!(export().is_err());
    fs::remove_file(&bad)?;
    fs::hard_link(state.join("native/node-2.json"), &bad)?;
    assert!(export().is_err());
    Ok(())
}

#[test]
fn accepts_only_canonical_data_names() {
    for name in [
        "native/identity.bin",
        "native/node-3.json",
        "otbr/thread/0_abc.data",
        "rules.json",
        "settings.json",
    ] {
        assert!(accepted(name));
    }
    for name in [
        "",
        "/rules.json",
        "../rules.json",
        "native/node-03.json",
        "native/.labels.lock",
        "native/node--1.json",
        "native/node-1/2.json",
        "native/access.json",
        "scripts/../notify",
        "scripts//notify",
        "otbr/thread/a-tmp.data",
        "otbr/thread/../x.data",
        "otbr/thread/0.data/other.data",
        "native/identity.bin/",
    ] {
        assert!(!accepted(name));
    }
    assert!(password(Zeroizing::new("short".to_owned())).is_err());
}
