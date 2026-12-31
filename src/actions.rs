//! Configure or preview local rules without sending commands to the devices.
use std::{
    fs::File,
    io::ErrorKind,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};

use crate::{
    PowerState,
    rules::{self, ButtonRule, Input, Press, Rule, Shutoff, Target},
};

/// Keep the returned file open for the lifetime of the action runner.
pub(crate) fn acquire_lock() -> Result<File> {
    lock_in(Path::new("state"))
}

fn lock_in(dir: &Path) -> Result<File> {
    ensure!(
        dir.symlink_metadata()
            .context("Run from your gateway folder after up")?
            .is_dir(),
        "Expected a real state directory"
    );
    let path = dir.join("actions.lock");
    match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        meta => ensure!(meta?.is_file(), "Expected a regular actions.lock file"),
    }
    let file = File::options()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .context("Opening the action runner lock")?;
    ensure!(
        file.metadata()?.mode() & 0o7777 == 0o600,
        "Expected private actions.lock permissions (0600)"
    );
    file.try_lock().context("Another action runner is active")?;
    Ok(file)
}

#[derive(Subcommand)]
pub enum RuleCommand {
    /// Show saved rules using the same names as the dashboard.
    List {
        /// Show the underlying Matter node and endpoint numbers.
        #[arg(long)]
        ids: bool,
    },
    /// Bind both buttons at once. Button 2 turns on, button 1 turns off.
    Switch {
        /// Remote node ID.
        remote: u64,
        /// Plug or light node ID.
        target: u64,
        /// Plug or light endpoint.
        #[arg(default_value_t = 1)]
        endpoint: u16,
        /// Swap the on and off buttons.
        #[arg(long)]
        reverse: bool,
    },
    /// Set or update a motion link. Motion turns on immediately.
    Motion {
        /// Motion sensor node ID.
        sensor: u64,
        /// Occupancy Sensing endpoint on the sensor.
        input: u16,
        /// Plug or light node ID.
        target: u64,
        /// On/Off endpoint on the plug or light.
        #[arg(default_value_t = 1)]
        endpoint: u16,
        /// Seconds of clear time before switching off. Zero turns off immediately.
        #[arg(
            long,
            alias = "off-delay-secs",
            value_name = "SECONDS",
            value_parser = clap::value_parser!(u32).range(..=i64::from(rules::MAX_DELAY)),
            default_value_t = 0,
            conflicts_with = "remove"
        )]
        off_delay: u32,
        /// Remove this link, leaving any button rules intact.
        #[arg(long)]
        remove: bool,
    },
    /// Preview both motion states using saved rules without switching power.
    TestMotion { sensor: u64, input: u16 },
    /// Save one action after checking both endpoints.
    Add(Binding),
    /// Remove an exact action, even if a device is offline.
    Remove(Binding),
    /// Preview a press without contacting the target.
    Test {
        remote: u64,
        button: u16,
        #[arg(long)]
        double: bool,
    },
}

#[derive(Args)]
pub struct Binding {
    remote: u64,
    button: u16,
    state: PowerState,
    target: u64,
    #[arg(default_value_t = 1)]
    endpoint: u16,
    #[arg(long)]
    double: bool,
}

impl From<Binding> for Rule {
    fn from(b: Binding) -> Self {
        Self::Button(ButtonRule {
            node: b.remote,
            button: b.button,
            presses: if b.double { 2 } else { 1 },
            target: Target {
                node: b.target,
                endpoint: b.endpoint,
            },
            on: matches!(b.state, PowerState::On),
        })
    }
}

fn switch(remote: u64, target: u64, endpoint: u16, reverse: bool) -> [Rule; 2] {
    [2, 1].map(|button| {
        Rule::Button(ButtonRule {
            node: remote,
            button,
            presses: 1,
            target: Target {
                node: target,
                endpoint,
            },
            on: (button == 2) != reverse,
        })
    })
}

fn add(changes: &[Rule]) -> Result<()> {
    rules::add(changes, crate::native::validate_bindings)?;
    for r in changes {
        println!("Saved {r}");
    }
    eprintln!("The running gateway applies saved rules.");
    Ok(())
}

fn remove(rule: Rule) -> Result<()> {
    rules::remove(rule)?;
    match rule {
        Rule::Button(_) | Rule::Contact { .. } | Rule::Notify { .. } => println!("Removed {rule}"),
        // A removal identifies the link by endpoints, regardless of its old delay.
        Rule::Motion { sensor, target, .. } => println!("Removed {sensor} motion → {target}"),
    }
    Ok(())
}

impl RuleCommand {
    pub fn execute(self) -> Result<()> {
        match self {
            Self::Switch {
                remote,
                target,
                endpoint,
                reverse,
            } => add(&switch(remote, target, endpoint, reverse)),
            Self::Add(binding) => add(&[binding.into()]),
            Self::Remove(binding) => remove(binding.into()),
            Self::Motion {
                sensor,
                input,
                target,
                endpoint,
                off_delay,
                remove: deleting,
            } => {
                let rule = Rule::Motion {
                    revision: 0,
                    off_delay_secs: off_delay,
                    sensor: Target {
                        node: sensor,
                        endpoint: input,
                    },
                    target: Target {
                        node: target,
                        endpoint,
                    },
                };
                if deleting { remove(rule) } else { add(&[rule]) }
            }
            Self::TestMotion { sensor, input } => {
                let saved = rules::records(Path::new("state"))?;
                for occupied in [true, false] {
                    preview(
                        Input::Motion {
                            node: sensor,
                            endpoint: input,
                            occupied,
                        },
                        &saved,
                    );
                }
                Ok(())
            }
            Self::List { ids } => {
                let saved = rules::records(Path::new("state"))?;
                if saved.is_empty() {
                    println!("No rules configured.");
                    return Ok(());
                }
                let summaries = if ids {
                    None
                } else {
                    crate::native::saved_summaries(&saved)
                        .map_err(|err| {
                            eprintln!("Could not read device labels. Showing IDs. {err}");
                        })
                        .ok()
                };
                for (index, record) in saved.into_iter().enumerate() {
                    let status = if record.enabled { "active" } else { "paused" };
                    let title = if record.name.is_empty() {
                        String::new()
                    } else {
                        format!("{}  ", record.name)
                    };
                    if let Some(names) = &summaries {
                        println!("[{status}] {title}{}", names[index]);
                        continue;
                    }
                    let alerts = record
                        .notification
                        .as_ref()
                        .map(|n| {
                            if record.rule.target().is_some() {
                                format!("  notify {:?}", n.notify)
                            } else {
                                format!(" {:?}", n.notify)
                            }
                        })
                        .unwrap_or_default();
                    println!("[{status}] {title}{}{alerts}", record.rule);
                }
                Ok(())
            }
            Self::Test {
                remote,
                button,
                double,
            } => {
                preview(
                    Input::Button(Press {
                        node: remote,
                        endpoint: button,
                        count: if double { 2 } else { 1 },
                        number: 0,
                    }),
                    &rules::records(Path::new("state"))?,
                );
                Ok(())
            }
        }
    }
}

fn preview(input: Input, records: &[rules::Record]) {
    let lines = preview_lines(input, records);
    if lines.is_empty() {
        println!("No rule for {input:?}");
    }
    for action in lines {
        println!("Preview  {action}");
    }
}

fn preview_lines(input: Input, records: &[rules::Record]) -> Vec<String> {
    let saved: Vec<_> = records
        .iter()
        .filter(|r| r.enabled)
        .map(|r| r.rule)
        .collect();
    let trigger = match input {
        Input::Motion {
            node,
            endpoint,
            occupied,
        } => rules::Trigger::Motion {
            motion: Target { node, endpoint },
            occupied,
        },
        Input::Contact {
            node,
            endpoint,
            closed,
        } => rules::Trigger::Boolean {
            boolean: Target { node, endpoint },
            value: closed,
        },
        Input::Button(press) => rules::Trigger::Button {
            button: Target {
                node: press.node,
                endpoint: press.endpoint,
            },
            presses: press.count,
        },
    };
    let mut lines = Vec::new();
    for r in records.iter().filter(|r| r.enabled) {
        if let Some(action) = preview_action(r.rule, input, &saved) {
            lines.push(action);
        }
        if let Some(n) = &r.notification
            && r.rule.trigger() == trigger
        {
            lines.push(format!(
                "{trigger} → notify {:?} if enabled in Settings",
                n.notify
            ));
        }
    }
    lines
}

fn preview_action(rule: Rule, input: Input, saved: &[Rule]) -> Option<String> {
    let (target, on) = rule.action(input)?;
    Some(match rule {
        Rule::Button(_) | Rule::Contact { .. } => rule.to_string(),
        Rule::Notify { .. } => return None,
        Rule::Motion { sensor, .. } if on => format!("{sensor} motion detected → {target} on"),
        Rule::Motion { sensor, .. } => {
            let delay = Shutoff::new(target, saved).delay();
            let mut action = format!("{sensor} motion clear → {target} off");
            if delay > 0 {
                action.push_str(&format!(" after {delay} s"));
            }
            action
        }
    })
}

pub(crate) fn affected_targets(input: Input, saved: &[Rule]) -> impl Iterator<Item = Target> {
    saved
        .iter()
        .filter_map(move |r| r.action(input).map(|(target, _)| target))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::OffTimers;
    use clap::Parser;
    use std::{
        fs::{self, Permissions},
        os::unix::fs::PermissionsExt,
        time::{Duration, Instant},
    };

    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        command: RuleCommand,
    }

    #[test]
    fn preview_reports_notifications_without_sending_them() -> Result<()> {
        let source = Target {
            node: 5,
            endpoint: 2,
        };
        let motion = Rule::Motion {
            sensor: source,
            target: Target {
                node: 4,
                endpoint: 1,
            },
            off_delay_secs: 90,
            revision: 0,
        };
        let mut record = rules::legacy_record(motion)?;
        record.notification = Some(rules::Notification {
            notify: vec![rules::Channel::Script],
            message: String::new(),
        });
        let input = |occupied| Input::Motion {
            node: 5,
            endpoint: 2,
            occupied,
        };
        let lines = preview_lines(input(true), std::slice::from_ref(&record));
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains(" on") && lines[1].contains("Script"));
        assert_eq!(
            preview_lines(input(false), std::slice::from_ref(&record)).len(),
            1
        );
        record.rule = Rule::Notify {
            trigger: rules::Trigger::Motion {
                motion: source,
                occupied: false,
            },
        };
        assert!(preview_lines(input(true), std::slice::from_ref(&record)).is_empty());
        assert_eq!(
            preview_lines(input(false), std::slice::from_ref(&record)).len(),
            1
        );
        record.enabled = false;
        assert!(preview_lines(input(false), &[record]).is_empty());
        Ok(())
    }

    #[test]
    fn contact_preview_matches_the_edge_and_its_optional_notification() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let sensor = Target {
            node: 8,
            endpoint: 1,
        };
        let target = Target {
            node: 4,
            endpoint: 1,
        };
        for closed in [false, true] {
            rules::change_at(
                dir.path(),
                rules::Change::Create {
                    name: "Closet".into(),
                    rule: Rule::Contact {
                        sensor,
                        closed,
                        target,
                        on: !closed,
                    },
                    notification: (!closed).then(|| rules::Notification {
                        notify: vec![rules::Channel::Script],
                        message: String::new(),
                    }),
                },
                rules::Origin::Mcp,
                false,
                |_| Ok(()),
            )?;
        }
        let mut records = rules::records(dir.path())?;
        let contact = |endpoint, closed| Input::Contact {
            node: sensor.node,
            endpoint,
            closed,
        };
        let opened = preview_lines(contact(1, false), &records);
        assert_eq!(opened.len(), 2);
        assert_eq!(opened[0], format!("{sensor} contact opens → {target} on"));
        assert!(opened[1].contains("Script"));
        assert_eq!(
            preview_lines(contact(1, true), &records),
            [format!("{sensor} contact closes → {target} off")]
        );
        assert!(preview_lines(contact(2, false), &records).is_empty());
        records[0].enabled = false;
        assert!(preview_lines(contact(1, false), &records).is_empty());
        Ok(())
    }

    #[test]
    fn only_one_runner_can_hold_the_private_lock() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let first = lock_in(dir.path())?;
        assert_eq!(first.metadata()?.mode() & 0o7777, 0o600);
        assert!(lock_in(dir.path()).is_err());
        drop(first);
        drop(lock_in(dir.path())?);
        let path = dir.path().join("actions.lock");
        fs::set_permissions(&path, Permissions::from_mode(0o644))?;
        assert!(lock_in(dir.path()).is_err());
        fs::remove_file(&path)?;
        std::os::unix::fs::symlink("other", &path)?;
        assert!(lock_in(dir.path()).is_err());
        assert!(!dir.path().join("other").exists());
        Ok(())
    }

    #[test]
    fn motion_flags_preserve_delay_alias_and_exclude_removal() {
        let args = ["rule", "motion", "5", "2", "4"];
        for flag in ["--off-delay", "--off-delay-secs"] {
            let parsed = Cli::try_parse_from(args.into_iter().chain([flag, "90"])).unwrap();
            assert!(matches!(
                parsed.command,
                RuleCommand::Motion {
                    sensor: 5,
                    input: 2,
                    target: 4,
                    endpoint: 1,
                    off_delay: 90,
                    remove: false,
                }
            ));
            assert!(Cli::try_parse_from(args.into_iter().chain([flag, "90", "--remove"])).is_err());
        }
        assert!(matches!(
            Cli::try_parse_from(args.into_iter().chain(["--remove"]))
                .unwrap()
                .command,
            RuleCommand::Motion { remove: true, .. }
        ));
    }

    #[test]
    fn double_press_binding_has_its_own_preview() {
        let cli = Cli::try_parse_from(["rule", "add", "3", "2", "off", "4", "--double"]).unwrap();
        let RuleCommand::Add(binding) = cli.command else {
            unreachable!()
        };
        let rule = Rule::from(binding);
        let press = |count| {
            Input::Button(Press {
                node: 3,
                endpoint: 2,
                count,
                number: 1,
            })
        };
        assert!(preview_action(rule, press(1), &[rule]).is_none());
        assert_eq!(
            preview_action(rule, press(2), &[rule]).as_deref(),
            Some("node 3 button 2 double press → node 4 endpoint 1 off")
        );
    }

    const OUTLET: Target = Target {
        node: 4,
        endpoint: 1,
    };
    fn link(target: Target, off_delay_secs: u32) -> Rule {
        Rule::Motion {
            revision: 0,
            sensor: Target {
                node: 5,
                endpoint: 2,
            },
            target,
            off_delay_secs,
        }
    }
    fn motion(occupied: bool) -> Input {
        Input::Motion {
            node: 5,
            endpoint: 2,
            occupied,
        }
    }

    #[test]
    fn latest_clear_restarts_the_longest_delay_and_every_sensor_must_be_clear() {
        let other = Target {
            node: 8,
            endpoint: 1,
        };
        let second = Rule::Motion {
            revision: 0,
            sensor: other,
            target: OUTLET,
            off_delay_secs: 0,
        };
        let first = link(OUTLET, 90);
        let saved = [first, second];
        let at = Instant::now();
        let mut timers = OffTimers::default();
        let clear = Input::Motion {
            node: other.node,
            endpoint: other.endpoint,
            occupied: false,
        };
        timers.apply(first, motion(false), at, &saved);
        assert_eq!(
            timers.apply(second, clear, at + Duration::from_secs(20), &saved),
            Some((OUTLET, false, 90))
        );
        assert_eq!(timers.take_due(at + Duration::from_secs(109)), None);
        let group = timers.take_due(at + Duration::from_secs(110)).unwrap();
        assert_ne!(group, Shutoff::new(OUTLET, &[first]));
        assert_ne!(group, Shutoff::new(OUTLET, &[link(OUTLET, 5), second]));
        assert_eq!(
            group.sensors().collect::<Vec<_>>(),
            [
                Target {
                    node: 5,
                    endpoint: 2
                },
                other
            ]
        );
        assert_eq!(
            preview_action(second, clear, &saved).as_deref(),
            Some("node 8 endpoint 1 motion clear → node 4 endpoint 1 off after 90 s")
        );
        assert_eq!(
            preview_action(first, motion(true), &saved).as_deref(),
            Some("node 5 endpoint 2 motion detected → node 4 endpoint 1 on")
        );
        for blocked in group.sensors() {
            timers.apply(first, motion(false), at, &saved);
            timers.retain_clear(|sensor| sensor != blocked);
            assert!(timers.take_due(at + Duration::from_secs(120)).is_none());
        }
        timers.apply(first, motion(false), at, &saved);
        timers.retain_clear(|_| true);
        assert_eq!(timers.take_due(at + Duration::from_secs(90)), Some(group));
    }

    #[test]
    fn stale_inputs_can_cancel_only_their_own_pending_actions() {
        let at = Instant::now();
        let other = Target {
            node: 7,
            endpoint: 1,
        };
        let other_rule = Rule::Motion {
            revision: 0,
            sensor: Target {
                node: 8,
                endpoint: 1,
            },
            target: other,
            off_delay_secs: 60,
        };
        let other_clear = Input::Motion {
            node: 8,
            endpoint: 1,
            occupied: false,
        };
        let saved = [link(OUTLET, 90), switch(3, 4, 1, false)[0], other_rule];
        for input in [
            motion(true),
            motion(false),
            Input::Button(Press {
                node: 3,
                endpoint: 2,
                count: 1,
                number: 7,
            }),
        ] {
            let mut timers = OffTimers::default();
            timers.apply(saved[0], motion(false), at, &saved);
            timers.apply(other_rule, other_clear, at, &saved);
            for target in affected_targets(input, &saved) {
                timers.cancel(target);
            }
            assert_eq!(
                timers.take_due(at + Duration::from_secs(60)),
                Some(Shutoff::new(other, &saved))
            );
            assert_eq!(timers.take_due(at + Duration::from_secs(90)), None);
        }
    }

    #[test]
    fn motion_is_immediate_and_reentry_requires_a_full_new_delay() {
        let mut timers = OffTimers::default();
        let rule = link(OUTLET, 90);
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        assert_eq!(
            timers.apply(rule, motion(true), at(0), &[rule]),
            Some((OUTLET, true, 0))
        );
        assert_eq!(
            timers.apply(rule, motion(false), at(20), &[rule]),
            Some((OUTLET, false, 90))
        );
        assert_eq!(timers.take_due(at(109)), None);
        assert_eq!(
            timers.wait(at(109), Duration::from_secs(20)),
            Duration::from_secs(1)
        );
        timers.apply(rule, motion(true), at(109), &[rule]);
        assert_eq!(timers.take_due(at(110)), None);
        timers.apply(rule, motion(false), at(130), &[rule]);
        assert_eq!(timers.take_due(at(219)), None);
        assert_eq!(
            timers.take_due(at(220)),
            Some(Shutoff::new(OUTLET, &[rule]))
        );
        assert_eq!(timers.take_due(at(221)), None);
    }

    #[test]
    fn buttons_cancel_only_the_matching_outlet_timer() {
        let now = Instant::now();
        let other_outlet = Target {
            node: 9,
            endpoint: 1,
        };
        let other = link(other_outlet, 60);
        for button in [1, 2] {
            let mut timers = OffTimers::default();
            timers.apply(link(OUTLET, 90), motion(false), now, &[link(OUTLET, 90)]);
            timers.apply(other, motion(false), now, &[other]);
            let press = Input::Button(Press {
                node: 3,
                endpoint: button,
                count: 1,
                number: 1,
            });
            let actions = switch(3, 4, 1, false)
                .into_iter()
                .filter_map(|rule| timers.apply(rule, press, now, &[rule]))
                .collect::<Vec<_>>();
            assert_eq!(actions, vec![(OUTLET, button == 2, 0)]);
            assert_eq!(
                timers.take_due(now + Duration::from_secs(60)),
                Some(Shutoff::new(other_outlet, &[other]))
            );
            assert_eq!(timers.take_due(now + Duration::from_secs(90)), None);
        }
    }

    #[test]
    fn zero_delay_is_immediate_and_timer_wait_is_bounded() {
        let now = Instant::now();
        let mut timers = OffTimers::default();
        let check = Duration::from_secs(20);
        assert_eq!(
            timers.apply(link(OUTLET, 0), motion(false), now, &[link(OUTLET, 0)]),
            Some((OUTLET, false, 0))
        );
        assert_eq!(timers.wait(now, check), check);
        assert_eq!(timers.take_due(now), None);
        timers.apply(link(OUTLET, 120), motion(false), now, &[link(OUTLET, 120)]);
        assert_eq!(timers.wait(now, check), check);
        assert_eq!(
            timers.wait(now + Duration::from_secs(121), check),
            Duration::ZERO
        );
    }

    #[test]
    fn single_taps_on_the_two_bilresa_endpoints_have_opposite_effects() {
        let rules = switch(3, 9, 1, false);
        let actions = |node, button, count| {
            rules
                .iter()
                .filter_map(|r| {
                    r.action(Input::Button(Press {
                        node,
                        endpoint: button,
                        count,
                        number: 1,
                    }))
                })
                .map(|(target, on)| (target.node, target.endpoint, on))
                .collect::<Vec<_>>()
        };
        assert_eq!(actions(3, 2, 1), vec![(9, 1, true)]);
        assert_eq!(actions(3, 1, 1), vec![(9, 1, false)]);
        assert!(actions(3, 2, 2).is_empty());
        assert!(actions(5, 2, 1).is_empty());
        assert!(matches!(
            switch(3, 9, 1, true)[0],
            Rule::Button(ButtonRule { on: false, .. })
        ));
    }
}
