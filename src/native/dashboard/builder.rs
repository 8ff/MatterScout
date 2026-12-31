//! The form builds the same named document as the JSON editor. Neither step
//! writes state. The reviewed draft returns to the normal save path with the
//! original rule revision and device catalog intact.
use super::*;
use crate::{
    native::{
        authoring::{Directory, EventChoice},
        forms::{Composer, Effects},
    },
    rules::{Channel, MAX_DELAY, MAX_MESSAGE, Trigger},
};
use anyhow::{Result, ensure};
use serde_json::json;

fn selected(active: bool) -> &'static str {
    if active { " selected" } else { "" }
}

fn motion(choice: &EventChoice<'_>) -> bool {
    matches!(choice.trigger, Trigger::Motion { occupied: true, .. })
}

fn actionable(choice: &EventChoice<'_>, can_switch: bool, can_notify: bool) -> bool {
    can_notify || (can_switch && choice.allows("turn_on"))
}

fn power(rule: Rule) -> Option<(Target, bool)> {
    match rule {
        Rule::Button(button) => Some((button.target, button.on)),
        Rule::Contact { target, on, .. } => Some((target, on)),
        Rule::Motion { target, .. } => Some((target, true)),
        Rule::Notify { .. } => None,
    }
}

fn verb(on: bool) -> &'static str {
    if on { "turn_on" } else { "turn_off" }
}

// A paused contact can be rediscovered as a generic Boolean sensor. Its
// numeric trigger still exists, but the original power action is no longer
// allowed. Check the whole saved rule both when listing it and on POST.
fn saved_event(record: &Record, directory: &Directory, channels: &[Channel]) -> Option<usize> {
    if record
        .notification
        .as_ref()
        .is_some_and(|n| n.notify.iter().any(|c| !channels.contains(c)))
        || matches!(record.rule, Rule::Motion { off_delay_secs, .. } if off_delay_secs > MAX_DELAY)
    {
        return None;
    }
    let action = power(record.rule);
    if action.is_some_and(|(target, _)| !directory.power_outputs().any(|(_, t)| *t == target)) {
        return None;
    }
    directory.event_choices().position(|choice| {
        choice.trigger == record.rule.trigger()
            && action.is_none_or(|(_, on)| choice.allows(verb(on)))
    })
}

pub(super) fn choose(
    html: &mut String,
    data: &Snapshot,
    token: &str,
    directory: &Directory,
    original: Option<&Record>,
) {
    let channels = data.settings.rule_channels();
    if data.labels_error {
        html.push_str(
            "<p class=\"hint\">Device names are unavailable. Reload Rules before editing.</p>",
        );
        return;
    }
    let hidden = format!(
        r#"{}<input type="hidden" name="catalog" value="{}">"#,
        links::hidden_key(token, original.map(Record::key).as_ref()),
        directory.version()
    );
    if let Some(record) = original {
        let Some(index) = saved_event(record, directory, &channels) else {
            html.push_str("<p class=\"hint\">This rule has an unavailable device, action, channel or delay. Review the JSON before editing.</p>");
            return;
        };
        // Keep the full selector on the individual editor. Repeating it for
        // every saved rule makes the page grow with rules × events.
        write!(html, r#"<form class="rule-choice" action="/rules/compose" method="post">{hidden}<input type="hidden" name="event" value="{index}"><button class="primary">Edit event or actions</button></form>"#).unwrap();
        return;
    }
    let can_switch = directory.power_outputs().next().is_some();
    if !directory
        .event_choices()
        .any(|e| actionable(&e, can_switch, !channels.is_empty()))
    {
        html.push_str(if data.cards.is_empty() {
            r#"<p class="hint"><a href="/pair">Pair a device</a> to start building rules.</p>"#
        } else {
            r##"<p class="hint">No matching events and actions. Add a supported device or <a href="/settings#notifications">enable rule notifications</a>.</p>"##
        });
        return;
    }
    event_picker(html, directory, &hidden, !channels.is_empty(), None);
}

fn event_picker(
    html: &mut String,
    directory: &Directory,
    hidden: &str,
    can_notify: bool,
    active: Option<usize>,
) {
    let can_switch = directory.power_outputs().next().is_some();
    write!(
        html,
        r#"<form class="rule-choice" action="/rules/compose" method="post">{hidden}
<label>When<select name="event" required><option value="">Choose an event</option>"#
    )
    .unwrap();
    for (index, event) in directory
        .event_choices()
        .enumerate()
        .filter(|(_, event)| actionable(event, can_switch, can_notify))
    {
        write!(
            html,
            r#"<option value="{index}"{}>{}</option>"#,
            selected(active == Some(index)),
            escape(&event.label())
        )
        .unwrap();
    }
    let button = if active.is_some() {
        "Use this event"
    } else {
        "Choose action"
    };
    write!(
        html,
        r#"</select></label><button class="primary">{button}</button></form>"#
    )
    .unwrap();
}

pub(in crate::native) struct Editor<'a> {
    view: &'a Snapshot,
    directory: &'a Directory,
    form: &'a Composer,
    token: &'a str,
    event: EventChoice<'a>,
    record: Option<&'a Record>,
}

impl<'a> Editor<'a> {
    pub fn new(
        view: &'a Snapshot,
        directory: &'a Directory,
        form: &'a Composer,
        token: &'a str,
    ) -> Option<Self> {
        if view.preview
            || view.rules_error
            || view.labels_error
            || form.catalog != directory.version()
        {
            return None;
        }
        let record = match &form.key {
            Some(key) => Some(view.rules.iter().find(|r| &r.key() == key)?),
            None => None,
        };
        let event = directory.event_choices().nth(form.event)?;
        let channels = view.settings.rule_channels();
        if !actionable(
            &event,
            directory.power_outputs().next().is_some(),
            !channels.is_empty(),
        ) || record.is_some_and(|r| saved_event(r, directory, &channels).is_none())
        {
            return None;
        }
        Some(Self {
            view,
            directory,
            form,
            token,
            event,
            record,
        })
    }

    fn initial(&self) -> Effects {
        let mut values = Effects::default();
        if let Some(r) = self.record {
            values.name.clone_from(&r.name);
            if let Some((target, on)) = power(r.rule)
                && self.event.allows(verb(on))
                && let Some(index) = self
                    .directory
                    .power_outputs()
                    .position(|(_, t)| t == &target)
            {
                values.power = Some((on, index));
                if motion(&self.event)
                    && let Rule::Motion { off_delay_secs, .. } = r.rule
                {
                    values.delay = Some(off_delay_secs);
                }
            }
            if let Some(n) = &r.notification {
                values.notify.clone_from(&n.notify);
                values.message.clone_from(&n.message);
            }
        }
        values
    }

    pub fn draft(&self, values: &Effects) -> Result<String> {
        ensure!(
            values.power.is_some() || !values.notify.is_empty(),
            "Choose a power action or a notification."
        );
        ensure!(
            values.message.is_empty() || !values.notify.is_empty(),
            "Choose a notification channel for your message."
        );
        let mut then = json!({});
        if let Some((on, index)) = values.power {
            let verb = verb(on);
            ensure!(
                self.event.allows(verb),
                "Choose an action supported by this event."
            );
            let (device, _) = self
                .directory
                .power_outputs()
                .nth(index)
                .ok_or_else(|| anyhow::anyhow!("Choose a device from the list."))?;
            then[verb] = json!(device);
            if motion(&self.event) {
                let delay = values.delay.filter(|v| *v <= MAX_DELAY).ok_or_else(|| {
                    anyhow::anyhow!("Enter a delay between 0 and {MAX_DELAY} seconds.")
                })?;
                then["off_after_clear_seconds"] = json!(delay);
            }
        }
        if !values.notify.is_empty() {
            let channels = self.view.settings.rule_channels();
            ensure!(
                values.notify.iter().all(|c| channels.contains(c)),
                "A channel is unavailable. Check notification settings."
            );
            // Checkbox order is fixed. Preserve a saved order from JSON or
            // MCP so a no-op edit does not create a new rule revision.
            let notify = self
                .record
                .and_then(|r| r.notification.as_ref())
                .map(|n| &n.notify)
                .filter(|prior| {
                    prior.len() == values.notify.len()
                        && prior.iter().all(|c| values.notify.contains(c))
                })
                .unwrap_or(&values.notify);
            then["notify"] = json!(notify);
            if !values.message.is_empty() {
                then["message"] = json!(values.message);
            }
        }
        let mut rule = json!({"when": self.event.value(), "then": then});
        if !values.name.is_empty() {
            rule["name"] = json!(values.name);
        }
        Ok(rule.to_string())
    }

    fn page(&self, title: &str) -> String {
        let mut html = start(Page::Rules, self.view, None, None);
        write!(html,r#"<section><div class="heading"><h2>{title}</h2><a href="/rules">Back to rules</a></div><article class="rule action-editor">"#).unwrap();
        html
    }

    fn hidden(&self) -> String {
        format!(
            r#"{}<input type="hidden" name="catalog" value="{}">"#,
            links::hidden_key(self.token, self.form.key.as_ref()),
            self.form.catalog
        )
    }

    // Repeating this warning at confirmation makes a changed effect explicit
    // even if the user opens the event selector and skips the other fields.
    fn power_warning(&self, html: &mut String, values: &Effects) {
        let Some(record) = self.record else { return };
        let Some((_, on)) = power(record.rule) else {
            return;
        };
        let message = if !self.event.allows("turn_on") {
            "This event supports notifications only. Saving removes the previous power action."
        } else if !self.event.allows(verb(on)) {
            "This event cannot switch power off directly. Saving removes the previous switch-off action."
        } else if values.power.is_none() {
            "Saving removes the power action from this rule."
        } else if matches!(record.rule, Rule::Motion { .. }) && !motion(&self.event) {
            "This rule will no longer turn power off after motion clears."
        } else {
            return;
        };
        write!(
            html,
            r#"<p class="check-result invalid" role="alert">{message}</p>"#
        )
        .unwrap();
    }

    pub fn actions(&self, error: Option<&str>) -> String {
        let mut html = self.page("Choose action");
        let initial = self.initial();
        let values = self.form.effects.as_ref().unwrap_or(&initial);
        if let Some(problem) = error {
            write!(
                html,
                r#"<p class="check-result invalid" role="alert">{}</p>"#,
                escape(problem)
            )
            .unwrap();
        }
        write!(html, "<h3><bdi>{}</bdi></h3>", escape(&self.event.label())).unwrap();
        let channels = self.view.settings.rule_channels();
        if self.record.is_some() {
            html.push_str(r#"<details class="advanced-rule"><summary>Change event</summary><p class="hint">Changing the event discards unsaved edits. The new event keeps any saved actions it supports.</p>"#);
            event_picker(
                &mut html,
                self.directory,
                &self.hidden(),
                !channels.is_empty(),
                Some(self.form.event),
            );
            html.push_str("</details>");
        }
        self.power_warning(&mut html, values);
        write!(html, r#"<form class="rule-choice" action="/rules/draft" method="post">{}<input type="hidden" name="event" value="{}">"#,
            self.hidden(), self.form.event).unwrap();
        if self.event.allows("turn_on") && self.directory.power_outputs().next().is_some() {
            let (required, empty) = if channels.is_empty() {
                (" required", "Choose a power action")
            } else {
                ("", "No power action")
            };
            write!(
                html,
                r#"<label>Then<select name="power"{required}><option value="">{empty}</option>"#
            )
            .unwrap();
            for (index, (name, _)) in self.directory.power_outputs().enumerate() {
                for (on, verb) in [(true, "on"), (false, "off")] {
                    if on || self.event.allows("turn_off") {
                        write!(
                            html,
                            r#"<option value="{verb}-{index}"{}>Turn {verb} {}</option>"#,
                            selected(values.power == Some((on, index))),
                            escape(name)
                        )
                        .unwrap();
                    }
                }
            }
            html.push_str("</select></label>");
            if motion(&self.event) {
                write!(html,r#"<label>Turn off after motion clears (seconds)<input name="delay" type="number" min="0" max="{MAX_DELAY}" value="{}" required></label>"#,values.delay.unwrap_or(60)).unwrap();
                if !channels.is_empty() {
                    html.push_str(r#"<p class="hint">The delay applies only when this rule turns power on.</p>"#);
                }
            }
        } else {
            html.push_str(r#"<input type="hidden" name="power" value="">"#);
        }
        if !channels.is_empty() {
            html.push_str("<fieldset><legend>Notify via</legend>");
            for (kind, key, label) in [
                (Channel::Slack, "slack", "Slack"),
                (Channel::Script, "script", "Local script"),
            ] {
                if channels.contains(&kind) {
                    let checked = if values.notify.contains(&kind) {
                        " checked"
                    } else {
                        ""
                    };
                    write!(html,r#"<label><input type="checkbox" name="{key}" value="yes"{checked}> {label}</label>"#).unwrap();
                }
            }
            write!(html,r#"</fieldset><label>Message (optional)<input type="text" maxlength="{MAX_MESSAGE}" name="message" value="{}"></label>"#, escape(&values.message)).unwrap();
        }
        write!(html,r#"<label>Rule name (optional)<input name="name" type="text" maxlength="80" value="{}"></label>
<button class="primary">Preview rule</button></form></article></section></main></body></html>"#,escape(&values.name)).unwrap();
        html
    }

    pub fn preview(&self, text: &str, summary: &str, warnings: &[String]) -> String {
        let mut html = self.page("Review rule");
        if let Some(values) = &self.form.effects
            && !values.name.is_empty()
        {
            write!(html, "<h3><bdi>{}</bdi></h3>", escape(&values.name)).unwrap();
        }
        write!(
            html,
            r#"<p class="rule-preview"><bdi>{}</bdi></p>"#,
            escape(summary)
        )
        .unwrap();
        if let Some(values) = &self.form.effects
            && !values.message.is_empty()
        {
            write!(
                html,
                r#"<p>Message · <bdi>{}</bdi></p>"#,
                escape(&values.message)
            )
            .unwrap();
        }
        for warning in warnings {
            write!(html, r#"<p class="hint">{}</p>"#, escape(warning)).unwrap();
        }
        let status = if self.record.is_some_and(|r| !r.enabled) {
            "This rule will stay paused."
        } else {
            "The rule will run on the next matching event."
        };
        write!(html, r#"<p class="hint">{status}</p>"#).unwrap();
        if let Some(values) = &self.form.effects {
            self.power_warning(&mut html, values);
        }
        write!(html, r#"<form method="post" action="/rules/json">{}<input type="hidden" name="rule" value="{}"><button class="primary">Save rule</button></form></article></section></main></body></html>"#,self.hidden(),escape(text)).unwrap();
        html
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        native::settings::Filter,
        rules::{Notification, demo_change},
    };

    fn fixture(index: usize) -> Snapshot {
        let mut data = demo_home();
        data.demo = false;
        data.rules = vec![data.rules.remove(index)];
        for destination in [&mut data.settings.slack, &mut data.settings.script] {
            destination.revision = 1;
            destination.filters.push(Filter::Rules);
        }
        data.rules[0].notification = Some(Notification {
            notify: vec![Channel::Script, Channel::Slack],
            message: "Lights & doors".into(),
        });
        data
    }

    fn edit(data: &Snapshot, directory: &Directory, trigger: Trigger) -> Composer {
        Composer {
            key: Some(data.rules[0].key()),
            catalog: directory.version().to_owned(),
            event: directory
                .event_choices()
                .position(|c| c.trigger == trigger)
                .unwrap(),
            effects: None,
        }
    }

    #[test]
    fn unchanged_checkboxes_preserve_saved_order_and_rule_revision() -> Result<()> {
        let mut data = fixture(1);
        data.rules[0].enabled = false;
        let directory = Directory::new(&data.cards);
        let form = edit(&data, &directory, data.rules[0].rule.trigger());
        let editor = Editor::new(&data, &directory, &form, "token").unwrap();
        let mut values = editor.initial();
        values.notify = vec![Channel::Slack, Channel::Script];
        let text = editor.draft(&values)?;
        let change = directory.json_change(&text, form.key.clone(), Some(&form.catalog))?;
        let mut records = data.rules.clone();
        let mut generation = 0;
        demo_change(&mut records, &mut generation, change, false, |_| Ok(()))?;
        assert_eq!(records, data.rules);
        assert_eq!(generation, 0);

        values.notify.pop();
        let changed: serde_json::Value = serde_json::from_str(&editor.draft(&values)?)?;
        assert_eq!(changed["then"]["notify"], json!(["slack"]));
        Ok(())
    }

    #[test]
    fn reclassified_contact_cannot_lose_power_on_a_name_only_edit() {
        let mut data = fixture(0);
        let sensor = Target {
            node: 8,
            endpoint: 1,
        };
        data.cards.push(Card {
            node: sensor.node,
            name: "Entry".into(),
            paths: vec![Path::Boolean(1)],
            contacts: vec![1],
            ..Default::default()
        });
        let record = &mut data.rules[0];
        record.enabled = false;
        record.rule = Rule::Contact {
            sensor,
            closed: false,
            target: record.rule.target().unwrap(),
            on: true,
        };
        let trigger = record.rule.trigger();
        let directory = Directory::new(&data.cards);
        let old = edit(&data, &directory, trigger);
        assert!(Editor::new(&data, &directory, &old, "token").is_some());
        data.cards.last_mut().unwrap().contacts.clear();
        let directory = Directory::new(&data.cards);
        let current = edit(&data, &directory, trigger);
        assert!(Editor::new(&data, &directory, &old, "token").is_none());
        assert!(Editor::new(&data, &directory, &current, "token").is_none());
        let mut html = String::new();
        choose(&mut html, &data, "token", &directory, Some(&data.rules[0]));
        assert!(html.contains("Review the JSON"));
        assert!(!html.contains("/rules/compose"));
    }

    #[test]
    fn choosing_another_event_cannot_bypass_an_unavailable_saved_action() {
        let mut data = fixture(2);
        let other = demo_home().rules[0].rule.trigger();
        let can_edit = |view: &Snapshot| {
            let directory = Directory::new(&view.cards);
            let form = edit(view, &directory, other);
            Editor::new(view, &directory, &form, "token").is_some()
        };
        assert!(can_edit(&data));
        data.settings.script.paused = true;
        assert!(!can_edit(&data));
        data.settings.script.paused = false;
        let original = data.rules[0].rule;
        if let Rule::Motion { off_delay_secs, .. } = &mut data.rules[0].rule {
            *off_delay_secs = MAX_DELAY + 1;
        }
        assert!(!can_edit(&data));
        data.rules[0].rule = original;
        data.cards
            .retain(|c| c.node != original.target().unwrap().node);
        assert!(!can_edit(&data));
    }

    #[test]
    fn incompatible_event_changes_warn_at_action_and_save_steps() -> Result<()> {
        let sample = demo_home();
        let motion = sample.rules[2].rule.trigger();
        let button = sample.rules[0].rule.trigger();
        let power = Trigger::Power {
            power: sample.rules[0].rule.target().unwrap(),
            on: true,
        };
        for (index, trigger, warning) in [
            (1, motion, "cannot switch power off directly"),
            (0, power, "supports notifications only"),
            (2, button, "no longer turn power off after motion clears"),
        ] {
            let data = fixture(index);
            let directory = Directory::new(&data.cards);
            let mut form = edit(&data, &directory, trigger);
            let editor = Editor::new(&data, &directory, &form, "token").unwrap();
            assert!(editor.actions(None).contains(warning));
            form.effects = Some(editor.initial());
            let editor = Editor::new(&data, &directory, &form, "token").unwrap();
            let text = editor.draft(form.effects.as_ref().unwrap())?;
            let change = directory.json_change(&text, form.key.clone(), Some(&form.catalog))?;
            let (summary, warnings) = directory.preview(&change, &data.rules).unwrap();
            let html = editor.preview(&text, &summary, &warnings);
            assert!(html.find(warning).unwrap() < html.find("Save rule").unwrap());
        }
        Ok(())
    }

    #[test]
    fn saved_rules_share_one_event_list_until_opened() {
        let data = demo_home();
        let html = render(Page::Rules, &data, "token", None, None);
        assert_eq!(html.matches(r#"<select name="event""#).count(), 1);
        assert_eq!(
            html.matches("Edit event or actions").count(),
            data.rules.len()
        );
        let directory = Directory::new(&data.cards);
        let form = edit(&data, &directory, data.rules[2].rule.trigger());
        let editor = Editor::new(&data, &directory, &form, "token").unwrap();
        let html = editor.actions(None);
        assert!(html.contains("Change event"));
        assert!(html.contains(&format!(r#"<option value="{}" selected>"#, form.event)));
        assert!(html.contains(r#"<option value="on-0" selected>"#));
        assert!(!html.contains(r#"role="alert""#));
    }
}
