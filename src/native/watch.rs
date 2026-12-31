//! Small devices keep one independently recovering subscription per path.
//! Bigger nodes can share a heartbeat, but never a value or button cursor.
//! A new subscription snapshot is display-only, never an automation input.
use std::{
    cell::Cell,
    fmt,
    task::Poll,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use async_io::Timer;
use futures_lite::future::{or, poll_fn};
use rs_matter::{crypto::Crypto, utils::sync::IfMutex};

use super::{
    live::Stack,
    readings,
    reports::{PATHS_PER_SUBSCRIPTION, Path, Reports, Subscription, Value, rejected_selection},
    store::Node,
};
use crate::rules::{Input, Press};

#[derive(Debug, Clone, Copy)]
pub(super) enum Event {
    Ready {
        node: u64,
        path: Path,
        initial: Option<Value>,
    },
    Update {
        node: u64,
        path: Path,
        value: Value,
        at: Instant,
    },
    Lost {
        node: u64,
        path: Path,
    },
}

pub(super) fn endpoint(path: Path) -> u16 {
    match path {
        Path::Power(ep)
        | Path::Motion(ep)
        | Path::Button(ep)
        | Path::Temperature(ep)
        | Path::Boolean(ep)
        | Path::Humidity(ep) => ep,
    }
}

pub(super) fn path_of(raw: &str) -> Option<Path> {
    let (ep, rest) = raw.split_once('/')?;
    let ep = ep.parse::<u16>().ok()?;
    if ep == u16::MAX {
        return None;
    }
    Some(match rest {
        "6/0" => Path::Power(ep),
        "69/0" => Path::Boolean(ep),
        "1030/0" => Path::Motion(ep),
        "59/65532" => Path::Button(ep),
        "1026/0" => Path::Temperature(ep),
        "1029/0" => Path::Humidity(ep),
        _ => return None,
    })
}

impl Event {
    pub fn node(self) -> u64 {
        match self {
            Self::Lost { node, .. } | Self::Ready { node, .. } | Self::Update { node, .. } => node,
        }
    }
    pub fn input(self) -> Option<(Instant, Input)> {
        let Self::Update {
            node,
            path,
            value,
            at,
        } = self
        else {
            return None;
        };
        let input = match (path, value) {
            (Path::Button(endpoint), Value::Button { count, number }) => Input::Button(Press {
                node,
                endpoint,
                count,
                number,
            }),
            (Path::Motion(endpoint), Value::Motion(occupied)) => Input::Motion {
                node,
                endpoint,
                occupied,
            },
            // Boolean State only means open/closed on a contact endpoint.
            // The gateway verifies the node's type before acting on this.
            (Path::Boolean(endpoint), Value::Boolean(closed)) => Input::Contact {
                node,
                endpoint,
                closed,
            },
            _ => return None,
        };
        Some((at, input))
    }
}

impl fmt::Display for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (node, path, value, label) = match *self {
            Self::Lost { node, path } => {
                return write!(f, "node {node}  {path:?}  subscription lost, reconnecting");
            }
            Self::Ready {
                node,
                path,
                initial,
            } => (node, path, initial, "subscribed"),
            Self::Update {
                node, path, value, ..
            } => (node, path, Some(value), "report"),
        };
        write!(f, "node {node}  endpoint {}  {label}  ", endpoint(path))?;
        f.write_str(&reading(path, value))
    }
}

pub(super) fn reading(path: Path, value: Option<Value>) -> String {
    match value {
        Some(Value::Power(on)) => if on { "on" } else { "off" }.into(),
        Some(Value::Motion(occupied)) => if occupied {
            "motion detected"
        } else {
            "motion clear"
        }
        .into(),
        Some(Value::Button { count, number }) => format!("button ×{count}  event {number}"),
        Some(Value::Temperature(raw)) => readings::temperature(raw),
        Some(Value::Boolean(value)) => format!("boolean state {value}"),
        Some(Value::Humidity(raw)) => readings::humidity(raw),
        None if matches!(path, Path::Button(_)) => "button".into(),
        None => "no reading".into(),
    }
}

// Use up to three independent subscriptions before sharing a heartbeat.
// Balance larger inventories across requests. Keep extra endpoints beyond
// nine instead of silently dropping them on devices with more capacity.
fn groups(mut paths: Vec<Path>) -> Vec<Vec<Path>> {
    const SLOTS: usize = 3;
    let mut all = Vec::new();
    let mut seen = std::collections::HashSet::new();
    paths.retain(|p| seen.insert(*p));
    let mut paths = paths.into_iter();
    let count = paths
        .len()
        .min(SLOTS)
        .max(paths.len().div_ceil(PATHS_PER_SUBSCRIPTION));
    for remaining in (1..=count).rev() {
        let n = paths.len().div_ceil(remaining);
        all.push(paths.by_ref().take(n).collect());
    }
    all
}

async fn follow<'a>(
    node: u64,
    paths: &[Path],
    open: &impl AsyncFn(Vec<Path>) -> Result<Subscription<'a>>,
    publish: &impl Fn(Event),
) -> Result<()> {
    let mut delay = 3;
    loop {
        let error = match open(paths.to_vec()).await {
            Err(error) if paths.len() > 1 && rejected_selection(&error) => return Err(error),
            Err(error) => error,
            Ok(mut sub) => {
                let start = Instant::now();
                for &(path, initial) in &sub.initial {
                    publish(Event::Ready {
                        node,
                        path,
                        initial,
                    });
                }
                let error = loop {
                    match sub.next_timed().await {
                        Ok((at, path, value)) => publish(Event::Update {
                            node,
                            path,
                            value,
                            at,
                        }),
                        Err(error) => break error,
                    }
                };
                for &path in paths {
                    publish(Event::Lost { node, path });
                }
                if start.elapsed() >= Duration::from_secs(60) {
                    delay = 3;
                }
                error
            }
        };
        eprintln!("node {node}  {paths:?}  {error:#}  retrying in {delay} s");
        Timer::after(Duration::from_secs(delay)).await;
        delay = (delay * 2).min(30);
    }
}

async fn run_jobs<F: Future<Output = Result<()>>>(
    mut jobs: Vec<std::pin::Pin<Box<F>>>,
) -> Result<()> {
    poll_fn(|cx| {
        for job in &mut jobs {
            if let Poll::Ready(result) = job.as_mut().poll(cx) {
                return Poll::Ready(result);
            }
        }
        Poll::Pending
    })
    .await
}

async fn follow_group<'a>(
    node: u64,
    paths: Vec<Path>,
    open: &impl AsyncFn(Vec<Path>) -> Result<Subscription<'a>>,
    publish: &impl Fn(Event),
) -> Result<()> {
    // A partly implemented accessory can reject a request for one of the
    // paths it advertised. Isolate that group without disturbing live peers.
    // A transport interruption instead retries the same group in follow().
    let Err(error) = follow(node, &paths, open, publish).await else {
        return Ok(());
    };
    eprintln!("node {node}  {paths:?}  {error:#}  retrying individually");
    run_jobs(
        paths
            .iter()
            .map(|path| Box::pin(follow(node, std::slice::from_ref(path), open, publish)))
            .collect(),
    )
    .await
}

pub(super) async fn supervise<'a>(
    node: u64,
    paths: Vec<Path>,
    subscribe: impl AsyncFn(Vec<Path>) -> Result<Subscription<'a>>,
    publish: &impl Fn(Event),
) -> Result<()> {
    ensure!(!paths.is_empty(), "No shared nodes with supported events");
    // Serialize the Subscribe handshakes for this peer. Two simultaneous
    // keep_subs(false) requests would cancel one another. FIFO order lets
    // every endpoint try before a failed endpoint can take another turn.
    // Only this single task polls the waiters, so they share one waker.
    let ticket = Cell::new(0u64);
    let turn = IfMutex::<u64>::new(0);
    let open = async |paths| {
        let n = ticket.replace(ticket.get() + 1);
        let mut current = turn.lock_if(|&i| i == n).await;
        let result = subscribe(paths).await;
        *current += 1;
        result
    };
    // Once a route is live, polling reports and heartbeats never needs the
    // handshake lock. An unavailable sibling cannot delay a button press.
    run_jobs(
        groups(paths)
            .into_iter()
            .map(|paths| Box::pin(follow_group(node, paths, &open, publish)))
            .collect(),
    )
    .await
}

pub(super) async fn listen<C: Crypto>(
    stack: &Stack<'_, C>,
    updates: async_channel::Receiver<Node>,
    publish: impl Fn(Event),
) -> Result<()> {
    use futures_lite::Stream;
    let reports = Reports::default();
    // Add new nodes independently, without breaking the subscription to any
    // other node. Refreshing an unchanged device is a no-op.
    let mut jobs = std::collections::BTreeMap::new();
    let mut updates = std::pin::pin!(updates);
    let driver = poll_fn(|cx| {
        while let Poll::Ready(next) = updates.as_mut().poll_next(cx) {
            let node = next.context("Inventory channel closed")?;
            let paths: Vec<_> = node.paths.iter().filter_map(|s| path_of(s)).collect();
            let active = node.active() && !paths.is_empty();
            if active
                && jobs.get(&node.id).is_some_and(|(current, index, _)| {
                    current == &paths && *index == node.device_index
                })
            {
                continue;
            }
            let device = stack.device(node.id);
            if let Some(old) = jobs.remove(&node.id) {
                let live = reports.active_paths(device.fabric, node.id);
                drop(old);
                for path in live {
                    publish(Event::Lost {
                        node: node.id,
                        path,
                    });
                }
            }
            if !active {
                continue;
            }
            let routes = &reports;
            let job = Box::pin(supervise(
                node.id,
                paths.clone(),
                move |paths| {
                    routes.subscribe_group(
                        device.matter,
                        device.crypto,
                        device.fabric,
                        device.node,
                        paths,
                    )
                },
                &publish,
            ));
            jobs.insert(node.id, (paths, node.device_index, job));
        }
        for (_, _, job) in jobs.values_mut() {
            if let Poll::Ready(result) = job.as_mut().poll(cx) {
                return Poll::Ready(result);
            }
        }
        Poll::Pending
    });
    or(reports.serve(stack.matter, stack.crypto), driver).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_nodes_remain_separate_and_wider_nodes_use_bounded_subscriptions() {
        for n in 1..=32 {
            let paths: Vec<_> = (1..=n).map(Path::Button).collect();
            let plan = groups(paths.clone());
            assert_eq!(
                plan.len(),
                match n {
                    1 | 2 => usize::from(n),
                    3..=9 => 3,
                    _ => usize::from(n).div_ceil(3),
                }
            );
            assert!(plan.iter().all(|group| (1..=3).contains(&group.len())));
            assert_eq!(plan.into_iter().flatten().collect::<Vec<_>>(), paths);
        }
        let [a, b, c, d] = [1, 2, 3, 4].map(Path::Power);
        assert_eq!(groups(vec![a, b, c, d, a]), [vec![a, b], vec![c], vec![d]]);
    }

    #[test]
    fn convert_only_fresh_events_and_preserve_endpoint() {
        let path = path_of("2/59/65532").unwrap();
        let value = Value::Button {
            count: 1,
            number: 99,
        };
        let at = Instant::now();
        assert!(
            Event::Ready {
                node: 3,
                path,
                initial: Some(value)
            }
            .input()
            .is_none()
        );
        assert_eq!(
            Event::Update {
                node: 3,
                path,
                value,
                at
            }
            .input(),
            Some((
                at,
                Input::Button(Press {
                    node: 3,
                    endpoint: 2,
                    count: 1,
                    number: 99
                })
            ))
        );
        assert!(
            Event::Update {
                node: 3,
                path,
                value: Value::Motion(false),
                at
            }
            .input()
            .is_none()
        );
        assert!(Event::Lost { node: 3, path }.input().is_none());
        assert!(path_of("3/40/1").is_none());
    }
}
