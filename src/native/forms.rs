//! Parse the dashboard's form-encoded actions. Never put submitted values
//! into errors or diagnostics, especially setup codes and display labels.
use std::{
    collections::{BTreeMap, HashMap},
    fmt, mem,
    str::FromStr,
};
use zeroize::Zeroizing;

use super::{dashboard::Theme, settings};
use crate::rules::{Change, Channel, Key};

type Parsed<T> = Result<T, &'static str>;
const BAD: &str = "400 Bad Request";
const FORBIDDEN: &str = "403 Forbidden";
pub(super) const MAX_DEVICE_BUTTONS: usize = 64;

#[derive(PartialEq, Eq)]
pub(super) struct Composer {
    pub key: Option<Key>,
    pub catalog: String,
    pub event: usize,
    pub effects: Option<Effects>,
}

#[derive(Default, PartialEq, Eq)]
pub(super) struct Effects {
    pub name: String,
    pub power: Option<(bool, usize)>,
    pub delay: Option<u32>,
    pub notify: Vec<Channel>,
    pub message: String,
}

#[derive(PartialEq, Eq)]
pub(super) enum Action {
    Compose(Box<Composer>),
    Theme(Theme),
    Settings(settings::Edit),
    Power(u64, u16, bool),
    Pair(Zeroizing<String>),
    Rename {
        node: u64,
        name: String,
        room: String,
        label_revision: Option<String>,
        buttons: BTreeMap<u16, String>,
    },
    Read(u64),
    Refresh(u64),
    Report(u64),
    Edit(Change),
    Validate(Change),
    Json {
        key: Option<Key>,
        catalog: Option<String>,
        text: String,
        check: bool,
    },
}

impl fmt::Debug for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Compose(_) => "Compose",
            Self::Theme(_) => "Theme",
            Self::Settings(_) => "Settings([redacted])",
            Self::Power(..) => "Power",
            Self::Pair(_) => "Pair([redacted])",
            Self::Rename { .. } => "Rename",
            Self::Read(_) => "Read",
            Self::Refresh(_) => "Refresh",
            Self::Report(_) => "Report",
            Self::Edit(_) => "Edit",
            Self::Validate(_) => "Validate",
            Self::Json { .. } => "Json",
        })
    }
}

pub(super) fn fields(body: &str, token: &str) -> Parsed<HashMap<String, Zeroizing<String>>> {
    bounded_fields(body, token, 4 + settings::Filter::ALL.len())
}

fn bounded_fields(
    body: &str,
    token: &str,
    limit: usize,
) -> Parsed<HashMap<String, Zeroizing<String>>> {
    // Decode names before duplicate checks
    // and split before decoding, so an escaped '&' remains part of its value.
    let mut fields = HashMap::new();
    for pair in body.split('&') {
        let (raw, value) = pair.split_once('=').ok_or(BAD)?;
        let mut name = decode(raw)?;
        if fields.len() == limit
            || fields
                .insert(mem::take(&mut *name), decode(value)?)
                .is_some()
        {
            return Err(BAD);
        }
    }
    if token.is_empty() || fields.remove("csrf").as_ref().map(|s| s.as_str()) != Some(token) {
        return Err(FORBIDDEN);
    }
    Ok(fields)
}

pub(super) fn parse(path: &str, body: &str, token: &str) -> Parsed<Action> {
    let mut fields = if path == "/rules/draft" {
        bounded_fields(body, token, 11)?
    } else if path == "/device" {
        // CSRF, node, name, room, label revision and one field per button.
        bounded_fields(body, token, 5 + MAX_DEVICE_BUTTONS)?
    } else {
        fields(body, token)?
    };
    let mut take = |name: &str| fields.remove(name).ok_or(BAD);
    let action = match path {
        "/settings/theme" => Action::Theme(Theme::parse(&take("theme")?).ok_or(BAD)?),
        "/settings/slack" => Action::Settings(settings::Edit::parse(Channel::Slack, &mut fields)?),
        "/settings/script" => {
            Action::Settings(settings::Edit::parse(Channel::Script, &mut fields)?)
        }
        "/power" => Action::Power(
            node(&take("node")?)?,
            endpoint(&take("endpoint")?)?,
            state(&take("state")?)?,
        ),
        "/read" => Action::Read(node(&take("node")?)?),
        "/refresh" => Action::Refresh(node(&take("node")?)?),
        "/device/report" => Action::Report(node(&take("node")?)?),
        "/device" => Action::Rename {
            node: node(&take("node")?)?,
            name: mem::take(&mut *take("name")?),
            room: mem::take(&mut *take("room")?),
            label_revision: fields
                .remove("label_revision")
                .map(|value| revision(&value))
                .transpose()?,
            buttons: {
                if fields.len() > MAX_DEVICE_BUTTONS {
                    return Err(BAD);
                }
                let mut buttons = BTreeMap::new();
                for (key, mut label) in fields.drain() {
                    let suffix = key.strip_prefix("button_").ok_or(BAD)?;
                    let ep = endpoint(suffix)?;
                    // Canonical decimals prevent two fields naming one button.
                    if ep.to_string() != suffix {
                        return Err(BAD);
                    }
                    buttons.insert(ep, mem::take(&mut *label));
                }
                buttons
            },
        },
        "/pair" => {
            // Keep the original allocation. The commissioning parser checks
            // the actual QR payload or manual code, including its checksum.
            let mut code = take("code")?;
            let end = code.trim_end().len();
            code.truncate(end);
            let start = code.len() - code.trim_start().len();
            code.drain(..start);
            if !(1..=1024).contains(&code.len())
                || !code.bytes().all(|b| b.is_ascii_graphic() || b == b' ')
            {
                return Err(BAD);
            }
            Action::Pair(code)
        }
        "/rules/compose" | "/rules/draft" => {
            let key = rule_key(&take("id")?, &take("version")?)?;
            let catalog = revision(&take("catalog")?)?;
            let event = decimal(&take("event")?)?;
            let effects = if path == "/rules/draft" {
                let name = take("name")?.trim().to_owned();
                let power = match take("power")?.as_str() {
                    "" => None,
                    choice => {
                        let (mode, output) = choice.split_once('-').ok_or(BAD)?;
                        Some((state(mode)?, decimal(output)?))
                    }
                };
                let delay = fields.remove("delay").map(|s| decimal(&s)).transpose()?;
                let mut notify = vec![];
                for (field, channel) in [("slack", Channel::Slack), ("script", Channel::Script)] {
                    if let Some(v) = fields.remove(field) {
                        if v.as_str() != "yes" {
                            return Err(BAD);
                        }
                        notify.push(channel);
                    }
                }
                let message = fields
                    .remove("message")
                    .map(|s| s.trim().to_owned())
                    .unwrap_or_default();
                Some(Effects {
                    name,
                    power,
                    delay,
                    notify,
                    message,
                })
            } else {
                None
            };
            Action::Compose(Box::new(Composer {
                key,
                catalog,
                event,
                effects,
            }))
        }
        "/rules/json" => Action::Json {
            key: rule_key(&take("id")?, &take("version")?)?,
            text: mem::take(&mut *take("rule")?),
            catalog: fields
                .remove("catalog")
                .map(|value| revision(&value))
                .transpose()?,
            check: match fields.remove("check").as_ref().map(|s| s.as_str()) {
                None => false,
                Some("true") => true,
                Some(_) => return Err(BAD),
            },
        },
        "/rules/enable" | "/rules/remove" => {
            let key = rule_key(&take("id")?, &take("version")?)?.ok_or(BAD)?;
            Action::Edit(if path == "/rules/enable" {
                let enabled = take("enabled")?.parse::<bool>().map_err(|_| BAD)?;
                Change::SetEnabled { key, enabled }
            } else {
                Change::Delete { key }
            })
        }
        _ => return Err(BAD),
    };
    if !fields.is_empty() {
        return Err(BAD);
    }
    Ok(action)
}

fn decode(input: &str) -> Parsed<Zeroizing<String>> {
    // Decode once, without allocating a second copy for pairing data. Invalid
    // percent escapes and malformed UTF-8 also drop a zeroizing buffer.
    let mut decoded = Zeroizing::new(Vec::with_capacity(input.len()));
    let mut bytes = input.bytes();
    let hex =
        |digit: u8| -> Parsed<u8> { char::from(digit).to_digit(16).map(|n| n as u8).ok_or(BAD) };
    while let Some(byte) = bytes.next() {
        decoded.push(match byte {
            b'+' => b' ',
            b'%' => hex(bytes.next().ok_or(BAD)?)? * 16 + hex(bytes.next().ok_or(BAD)?)?,
            _ => byte,
        });
    }
    std::str::from_utf8(&decoded).map_err(|_| BAD)?;
    String::from_utf8(mem::take(&mut *decoded))
        .map(Zeroizing::new)
        .map_err(|_| BAD)
}

fn decimal<T: FromStr>(s: &str) -> Parsed<T> {
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(BAD);
    }
    s.parse().map_err(|_| BAD)
}

fn node(s: &str) -> Parsed<u64> {
    let n = decimal(s)?;
    (1..=0xffff_ffef_ffff_ffff)
        .contains(&n)
        .then_some(n)
        .ok_or(BAD)
}

fn endpoint(s: &str) -> Parsed<u16> {
    let ep = decimal(s)?;
    (1..u16::MAX).contains(&ep).then_some(ep).ok_or(BAD)
}

fn state(s: &str) -> Parsed<bool> {
    match s {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err(BAD),
    }
}

fn revision(value: &str) -> Parsed<String> {
    if value.len() != 16
        || !value
            .bytes()
            .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(BAD);
    }
    Ok(value.to_owned())
}

// Only a new rule may have an empty identity. Require both fields even then,
// so an incomplete edit never turns into a create.
fn rule_key(id: &str, version: &str) -> Parsed<Option<Key>> {
    if id.is_empty() && version.is_empty() {
        return Ok(None);
    }
    Ok(Some(Key {
        id: revision(id)?,
        version: revision(version)?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn submit(path: &str, fields: &str) -> Parsed<Action> {
        parse(path, &format!("csrf=local&{fields}"), "local")
    }

    #[test]
    fn support_report_accepts_only_one_node_and_csrf() {
        const PATH: &str = "/device/report";
        assert_eq!(submit(PATH, "node=9"), Ok(Action::Report(9)));
        for fields in [
            "node=0",
            "node=9&node=2",
            "node=9&endpoint=1",
            "node=9&state=on",
            "node=9&url=example",
            "node=9&report=data",
        ] {
            assert_eq!(submit(PATH, fields), Err(BAD));
        }
        assert_eq!(parse(PATH, "node=9", "local"), Err(FORBIDDEN));
    }

    #[test]
    fn accepts_named_targets_and_empty_label_resets() {
        assert_eq!(
            submit("/device", "node=4&name=Caf%C3%A9+%2B+closet&room=A%26B%3D1"),
            Ok(Action::Rename {
                node: 4,
                name: "Café + closet".into(),
                room: "A&B=1".into(),
                label_revision: None,
                buttons: BTreeMap::new(),
            })
        );
        assert_eq!(
            submit("/device", "name=&node=4&room="),
            Ok(Action::Rename {
                node: 4,
                name: String::new(),
                room: String::new(),
                label_revision: None,
                buttons: BTreeMap::new(),
            })
        );
        assert_eq!(submit("/refresh", "node=6"), Ok(Action::Refresh(6)));
        assert_eq!(submit("/read", "node=5"), Ok(Action::Read(5)));
        assert_eq!(
            submit("/power", "node=4&endpoint=1&state=off"),
            Ok(Action::Power(4, 1, false))
        );
    }

    #[test]
    fn device_form_preserves_button_case_and_explicit_resets() {
        let base = "node=3&name=Closet&room=&label_revision=abcdef0102030405";
        let action = submit(
            "/device",
            &format!("{base}&button_2=MiXeD%20%26%20%C3%A9&button_1="),
        )
        .unwrap();
        assert_eq!(format!("{action:?}"), "Rename");
        assert_eq!(
            action,
            Action::Rename {
                node: 3,
                name: "Closet".into(),
                room: String::new(),
                label_revision: Some("abcdef0102030405".into()),
                buttons: BTreeMap::from([(1, String::new()), (2, "MiXeD & é".into())]),
            }
        );
        for field in [
            "button_",
            "button_0",
            "button_01",
            "button_+1",
            "button_1A",
            "button_65535",
            "button_65536",
            "button_1=top&button_%31",
            "unrelated",
        ] {
            assert_eq!(submit("/device", &format!("{base}&{field}=x")), Err(BAD));
        }
    }

    #[test]
    fn label_revisions_must_be_canonical_and_only_belong_to_device_forms() {
        for bad in [
            "",
            "abcdef010203040",
            "abcdef01020304056",
            "Abcdef0102030405",
            "abcdef010203040g",
            "abcdef0102030405&label_%72evision=abcdef0102030405",
        ] {
            let body = format!("node=4&name=Remote&room=&label_revision={bad}");
            assert_eq!(submit("/device", &body), Err(BAD));
        }
        assert_eq!(
            submit("/read", "node=4&label_revision=abcdef0102030405"),
            Err(BAD)
        );
    }

    #[test]
    fn only_device_forms_have_the_larger_button_field_budget() {
        let mut body = String::from("node=4&name=Remote&room=&label_revision=abcdef0102030405");
        for ep in 1..=MAX_DEVICE_BUTTONS {
            body.push_str(&format!("&button_{ep}=Scene+{ep}"));
        }
        let Ok(Action::Rename { buttons, .. }) = submit("/device", &body) else {
            panic!("Expected all button names to fit");
        };
        assert_eq!(buttons.len(), MAX_DEVICE_BUTTONS);
        assert!(matches!(
            fields(&format!("csrf=local&{body}"), "local"),
            Err(BAD)
        ));
        body.push_str("&button_65534=Extra");
        assert_eq!(submit("/device", &body), Err(BAD));
        let legacy = body.replace("&label_revision=abcdef0102030405", "");
        assert_eq!(submit("/device", &legacy), Err(BAD));
    }

    #[test]
    fn setup_codes_keep_separators_and_stay_out_of_diagnostics() {
        for (input, expected) in [
            ("++0123-456+7890++", "0123-456 7890"),
            ("MT%3aAB%2DCD%2E123", "MT:AB-CD.123"),
        ] {
            let action = submit("/pair", &format!("code={input}")).unwrap();
            assert_eq!(format!("{action:?}"), "Pair([redacted])");
            assert!(matches!(action, Action::Pair(code) if *code == expected));
        }
        assert!(submit("/pair", &format!("code={}", "0".repeat(1024))).is_ok());
        assert_eq!(
            submit("/pair", &format!("code={}", "0".repeat(1025))),
            Err(BAD)
        );
        for value in ["", "+%20", "%00", "%0A1%0A2", "%c3%a9"] {
            assert_eq!(submit("/pair", &format!("code={value}")), Err(BAD));
        }
    }

    #[test]
    fn rejects_ambiguous_malformed_or_unverified_submissions() {
        assert_eq!(parse("/read", "node=4", "local"), Err(FORBIDDEN));
        assert_eq!(parse("/read", "csrf=wrong&node=4", "local"), Err(FORBIDDEN));
        for fields in [
            "node=4&csrf=local",
            "node=4&%6eode=4",
            "node=4&extra=",
            "node=4&",
            "node",
            "node=0",
            "node=18446744073709551615",
            "node=%2B4",
            "node=%",
            "node=%A",
            "node=%1Q",
            "node=%FF",
        ] {
            assert_eq!(submit("/read", fields), Err(BAD));
        }
        assert_eq!(submit("/pair", "code=%C0%AF"), Err(BAD));
        assert_eq!(submit("/device", "node=4&name=private"), Err(BAD));
        assert_eq!(submit("/power", "node=4&endpoint=65535&state=on"), Err(BAD));
        assert_eq!(submit("/power", "node=4&endpoint=0&state=off"), Err(BAD));
        assert_eq!(submit("/power", "node=4&endpoint=1&state=toggle"), Err(BAD));
        assert_eq!(submit("/read?node=4", "node=4"), Err(BAD));
    }

    const KEY: &str = "id=1234567890abcdef&version=defbad1234567890";
    fn key() -> Key {
        Key {
            id: "1234567890abcdef".into(),
            version: "defbad1234567890".into(),
        }
    }

    #[test]
    fn json_editor_preserves_the_original_for_checks_saves_and_retries() {
        // The form decoder must leave validation to the rule parser. It needs
        // even incomplete JSON so it can show the user's text with the error.
        let encoded = "%7B%0D%0A++%22name%22%3A+%22Caf%C3%A9+%26+TV%2B%22%2C%0D%0A";
        for (fields, key) in [("id=&version=", None), (KEY, Some(key()))] {
            for (submitter, check) in [("", false), ("&check=true", true)] {
                let body = format!("{fields}&rule={encoded}{submitter}");
                let action = submit("/rules/json", &body).unwrap();
                assert_eq!(format!("{action:?}"), "Json");
                assert_eq!(
                    action,
                    Action::Json {
                        key: key.clone(),
                        catalog: None,
                        text: "{\r\n  \"name\": \"Café & TV+\",\r\n".into(),
                        check,
                    }
                );
            }
        }
    }

    #[test]
    fn catalog_revision_is_optional_but_must_be_canonical_when_present() {
        for (fields, key) in [("id=&version=", None), (KEY, Some(key()))] {
            let body = format!("{fields}&rule=%7B%7D&catalog=abcdef0102030405&check=true");
            assert_eq!(
                submit("/rules/json", &body),
                Ok(Action::Json {
                    key,
                    catalog: Some("abcdef0102030405".into()),
                    text: "{}".into(),
                    check: true,
                }),
            );
            for bad in [
                "",
                "abcdef010203040",
                "abcdef01020304056",
                "Abcdef0102030405",
                "abcdef010203040g",
                "abcdef0102030405&%63atalog=abcdef0102030405",
            ] {
                let body = format!("{fields}&rule=%7B%7D&catalog={bad}");
                assert_eq!(submit("/rules/json", &body), Err(BAD));
            }
        }
    }

    #[test]
    fn pause_resume_and_delete_require_a_saved_rule() {
        for enabled in [true, false] {
            assert_eq!(
                submit("/rules/enable", &format!("{KEY}&enabled={enabled}")),
                Ok(Action::Edit(Change::SetEnabled {
                    key: key(),
                    enabled
                }))
            );
        }
        assert_eq!(
            submit("/rules/remove", KEY),
            Ok(Action::Edit(Change::Delete { key: key() }))
        );
        assert_eq!(submit("/rules/remove", "id=&version="), Err(BAD));
        assert_eq!(
            submit("/rules/enable", "id=&version=&enabled=true"),
            Err(BAD)
        );
        for value in ["1", "0", "False", "yes", ""] {
            assert_eq!(
                submit("/rules/enable", &format!("{KEY}&enabled={value}")),
                Err(BAD)
            );
        }
    }

    #[test]
    fn reject_partial_or_noncanonical_keys_and_unexpected_parameters() {
        for key in [
            "id=&version=defbad1234567890",
            "id=1234567890abcdef&version=",
            "id=",
            "version=",
            "id=1234567890abcdeF&version=defbad1234567890",
            "id=1234567890abcdef&version=defbad123456789",
            "id=1234567890abcdef&version=defbad123456789g",
        ] {
            assert_eq!(
                submit("/rules/json", &format!("{key}&rule=%7B%7D")),
                Err(BAD)
            );
            assert_eq!(submit("/rules/remove", key), Err(BAD));
            assert_eq!(
                submit("/rules/enable", &format!("{key}&enabled=true")),
                Err(BAD)
            );
        }
        assert_eq!(submit("/rules/json", KEY), Err(BAD));
        for suffix in [
            "rule=extra",
            "%72ule=extra",
            "name=extra",
            "enabled=false",
            "check=",
            "check=false",
            "check=1",
            "check=True",
            "check=true&check=true",
        ] {
            let body = format!("{KEY}&rule=%7B%7D&{suffix}");
            assert_eq!(submit("/rules/json", &body), Err(BAD));
        }
        assert_eq!(
            submit("/rules/remove", &format!("{KEY}&enabled=false")),
            Err(BAD)
        );
        assert_eq!(
            submit("/rules/enable", &format!("{KEY}&enabled=false&check=true")),
            Err(BAD)
        );
    }
}
