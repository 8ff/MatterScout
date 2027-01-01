//! Two hardware-free pages. Neither listener has an auth store, MCP handler,
//! commissioning worker, notification destination or connection to a radio.
use super::*;
use crate::{
    native::{
        dashboard::{demo_home, demo_map},
        reports::{Path, Value},
        watch::Event,
    },
    rules::{Input, Press, Record, Target, Trigger},
    stack::{self, Setup},
};
use anyhow::ensure;
use async_signal::{Signal, Signals};
use futures_lite::{StreamExt, future::block_on};
use std::net::Ipv4Addr;

pub(super) fn listener(loopback: bool) -> Result<Async<TcpListener>> {
    // Only a container with its own network needs an externally forwarded
    // socket. The TUN-independent waiting page always uses host loopback.
    let image = !loopback
        && crate::container::enabled()
        && ["/run/.containerenv", "/.dockerenv"]
            .iter()
            .any(|p| std::path::Path::new(p).is_file());
    let ip = if image {
        Ipv4Addr::UNSPECIFIED
    } else {
        Ipv4Addr::LOCALHOST
    };
    Async::<TcpListener>::bind((ip, 5580))
        .context("Cannot open the dashboard on port 5580. Check for another MatterScout instance.")
}

// The container's initial process must explicitly handle termination signals.
// Otherwise the kernel ignores Ctrl+C and the container engine has to kill it.
pub(super) async fn shutdown() -> Result<()> {
    let mut signals = Signals::new([Signal::Int, Signal::Term, Signal::Hup])?;
    signals.next().await.transpose()?;
    Ok(())
}

// The host sends only an issue code and closes the pipe to release the
// port. This process never mounts the host's devices or gateway data.
async fn host_status(status: &Cell<Setup>) -> Result<()> {
    use std::io::Read;
    loop {
        let code = blocking::unblock(|| {
            let mut byte = [0];
            std::io::stdin().read(&mut byte).map(|n| (n, byte[0]))
        })
        .await?;
        status.set(match code {
            (0, _) => return Ok(()),
            (_, b'M') => Setup::Missing,
            (_, b'D') => Setup::Multiple,
            (_, b'A') => Setup::Access,
            (_, b'T') => Setup::Tunnel,
            _ => anyhow::bail!("Unknown gateway status"),
        });
    }
}

pub(crate) fn waiting(loopback: bool) -> Result<()> {
    let socket = listener(loopback)?;
    let image = crate::container::enabled();
    let status = Cell::new(if image {
        Setup::Missing
    } else {
        stack::service_status()
    });
    println!("Waiting for gateway hardware. Open http://127.0.0.1:5580/ for details.");
    block_on(or(
        serve_pages(&socket, async |stream| {
            waiting_response(stream, status.get()).await
        }),
        async {
            if image {
                return or(shutdown(), host_status(&status)).await;
            }
            while status.get() != Setup::Detected {
                Timer::after(Duration::from_secs(2)).await;
                status.set(blocking::unblock(stack::service_status).await);
            }
            Ok(())
        },
    ))
}

pub(crate) fn recovery() -> Result<()> {
    let socket = listener(true)?;
    println!("Open http://127.0.0.1:5580/ for recovery guidance. Stop with Ctrl+C.");
    block_on(or(
        shutdown(),
        serve_pages(&socket, async |stream| {
            waiting_response(stream, Setup::Recovery).await
        }),
    ))
}

pub(crate) fn run() -> Result<()> {
    let socket = listener(false)?;
    let home = RefCell::new(Home::new());
    let server = Server {
        view: || home.borrow().data.clone(),
        power: async |node, endpoint, on| home.borrow_mut().power(Target { node, endpoint }, on),
        manage: async |action| home.borrow_mut().manage(action),
        mesh: MeshCache {
            data: RefCell::new(demo_map()),
            ..Default::default()
        },
        token: random_hex(),
        gate: Preview {
            home: &home,
            session: random_hex(),
        },
        reading: Cell::default(),
        uploading: Cell::default(),
        busy: Cell::default(),
    };
    println!("Open MatterScout at http://127.0.0.1:5580/ · Stop with Ctrl+C.");
    block_on(or(
        shutdown(),
        serve_pages(&socket, async |stream| server.demo_response(stream).await),
    ))
}

struct Preview<'a> {
    home: &'a RefCell<Home>,
    session: String,
}

struct Home {
    data: Snapshot,
    generation: u64,
    event: u64,
}

impl Home {
    fn new() -> Self {
        Self {
            data: demo_home(),
            generation: 0,
            event: 21,
        }
    }

    fn manage(&mut self, action: Action) -> Outcome {
        let (change, preview) = match action {
            Action::Edit(c) => (c, false),
            Action::Validate(c) => (c, true),
            _ => return Outcome::Rejected,
        };
        let cards = &self.data.cards;
        let supported = |target: Target, path: Path| {
            cards
                .iter()
                .any(|c| c.node == target.node && c.paths.contains(&path))
        };
        let check = |record: &Record| {
            ensure!(
                record.notification.is_none(),
                "Notifications are unavailable in the demo."
            );
            let trigger = match record.rule.trigger() {
                Trigger::Button { button, .. } => supported(button, Path::Button(button.endpoint)),
                Trigger::Motion { motion, .. } => supported(motion, Path::Motion(motion.endpoint)),
                _ => false,
            };
            ensure!(
                trigger
                    && record
                        .rule
                        .target()
                        .is_some_and(|t| supported(t, Path::Power(t.endpoint))),
                "Choose a button or motion sensor and a light from the sample devices."
            );
            Ok(())
        };
        match crate::rules::demo_change(
            &mut self.data.rules,
            &mut self.generation,
            change,
            preview,
            check,
        ) {
            Ok(()) => Outcome::Done,
            Err(e) => Outcome::RuleIssue(e.to_string()),
        }
    }

    fn power(&mut self, target: Target, on: bool) -> Result<()> {
        let Target { node, endpoint } = target;
        let card = self
            .data
            .cards
            .iter_mut()
            .find(|c| c.node == node)
            .context("Unknown sample device")?;
        let (_, state) = card
            .outlets
            .iter_mut()
            .find(|(ep, _)| *ep == endpoint)
            .context("Unknown sample outlet")?;
        if *state != Some(on) {
            *state = Some(on);
            card.readings = vec![format!(
                "endpoint {endpoint} {}",
                if on { "on" } else { "off" }
            )];
            card.readout.samples = card.readings.clone();
            card.readout.at = Some(Instant::now());
            self.data.activity.observe(Event::Update {
                node,
                path: Path::Power(endpoint),
                value: Value::Power(on),
                at: Instant::now(),
            });
        }
        Ok(())
    }

    fn press(&mut self, node: u64, endpoint: u16) -> Parsed<()> {
        let card = self
            .data
            .cards
            .iter_mut()
            .find(|c| c.node == node)
            .ok_or(FORBIDDEN)?;
        let index = card
            .paths
            .iter()
            .position(|p| *p == Path::Button(endpoint))
            .ok_or(FORBIDDEN)?;
        let reading = card.readings.get_mut(index).ok_or(FORBIDDEN)?;
        self.event += 1;
        let number = self.event;
        *reading = format!("endpoint {endpoint} button ×1  event {number}");
        self.data.activity.observe(Event::Update {
            node,
            path: Path::Button(endpoint),
            value: Value::Button { count: 1, number },
            at: Instant::now(),
        });
        let input = Input::Button(Press {
            node,
            endpoint,
            count: 1,
            number,
        });
        let commands: Vec<_> = self
            .data
            .rules
            .iter()
            .filter(|r| r.enabled)
            .filter_map(|r| r.rule.action(input))
            .collect();
        for (target, on) in commands {
            self.power(target, on).map_err(|_| FORBIDDEN)?;
        }
        Ok(())
    }
}

enum Visit {
    Page(Request),
    Press(u64, u16),
    Waiting,
    Setup,
    Samples(bool),
}

// This is a positive list of demo routes. Even if a browser still has a
// gateway cookie it cannot sign in, issue credentials or submit setup data.
async fn read_visit(
    reader: &mut (impl AsyncRead + Unpin),
    preview: Option<(&str, &str)>,
    theme: &mut Theme,
) -> Parsed<Visit> {
    let mut buf = request_buffer();
    let mut headers = [httparse::EMPTY_HEADER; 48];
    let Head {
        initial: _,
        req,
        end,
        used,
        len,
    } = read_head(
        reader,
        &mut buf,
        &mut headers,
        theme,
        if preview.is_none() {
            Scope::Status
        } else {
            Scope::Local
        },
    )
    .await?;
    let path = req.path.ok_or(BAD)?;
    let get = req.method == Some("GET") && len == 0 && used == end;
    let page_at = || page(if path == "/login" { "/" } else { path });
    let Some((token, session)) = preview else {
        if !get {
            return Err(FORBIDDEN);
        }
        page_at()?;
        return Ok(Visit::Waiting);
    };
    // A demo selection lasts for this process only. This cookie confers
    // no access to a live dashboard. The live server ignores it completely.
    let selection = unique(req.headers, "Cookie")?.and_then(|cookies| {
        cookies
            .split(';')
            .find_map(|pair| pair.trim().strip_prefix("ms_samples="))
    });
    let selected = selection.is_some_and(|value| {
        let (id, palette) = value.split_once('.').unwrap_or((value, ""));
        if id != session {
            return false;
        }
        if let Some(choice) = Theme::parse(palette) {
            *theme = choice;
        }
        true
    });
    if get {
        return match path {
            "/demo" => Ok(Visit::Samples(true)),
            "/setup" => Ok(Visit::Samples(false)),
            _ => {
                let request = page_at()?;
                Ok(if selected {
                    Visit::Page(request)
                } else {
                    Visit::Setup
                })
            }
        };
    }
    if !selected {
        return Err(FORBIDDEN);
    }
    if req.method != Some("POST")
        || !matches!(
            path,
            "/demo/press"
                | "/power"
                | "/rules/compose"
                | "/rules/draft"
                | "/rules/json"
                | "/rules/enable"
                | "/rules/remove"
                | "/settings/theme"
        )
    {
        return Err(FORBIDDEN);
    }
    browser_post(req.headers)?;
    let limit = if matches!(path, "/rules/json" | "/rules/draft") {
        MAX_RULE_FORM
    } else {
        MAX_FORM
    };
    if unique(req.headers, "Content-Type")? != Some("application/x-www-form-urlencoded")
        || !(1..=limit).contains(&len)
        || used - end > len
    {
        return Err(BAD);
    }
    let path = path.to_owned();
    buf.resize(end + len, 0);
    reader.read_exact(&mut buf[used..]).await.map_err(|_| BAD)?;
    let body = std::str::from_utf8(&buf[end..]).map_err(|_| BAD)?;
    if path == "/demo/press" {
        let mut fields = forms::fields(body, token)?;
        let node = decimal(&fields.remove("node").ok_or(BAD)?)?;
        let endpoint = decimal(&fields.remove("button").ok_or(BAD)?)?;
        if !fields.is_empty() {
            return Err(BAD);
        }
        return Ok(Visit::Press(node, endpoint));
    }
    Ok(Visit::Page(match forms::parse(&path, body, token)? {
        Action::Power(n, ep, on) => Request::Power(n, ep, on),
        action => Request::Action(action),
    }))
}

async fn visit(
    reader: &mut (impl AsyncRead + Unpin),
    preview: Option<(&str, &str)>,
    theme: &mut Theme,
) -> Parsed<Visit> {
    deadline(IO_LIMIT, read_visit(reader, preview, theme))
        .await
        .unwrap_or(Err("408 Request Timeout"))
}

async fn waiting_response(reader: &mut (impl AsyncRead + Unpin), issue: Setup) -> String {
    let mut theme = Theme::default();
    match visit(reader, None, &mut theme).await {
        Ok(Visit::Waiting) => themed_response(
            "200 OK",
            if issue == Setup::Recovery {
                ""
            } else {
                "Refresh: 5; url=/\r\n"
            },
            &dashboard::waiting(theme, issue),
            theme,
        ),
        Ok(_) => response(FORBIDDEN, "", ""),
        Err(status) => themed_response(status, "", "", theme),
    }
}

impl<V, P, M> Server<V, P, M, Preview<'_>>
where
    M: AsyncFn(Action) -> Outcome,
    V: Fn() -> Snapshot,
    P: AsyncFn(u64, u16, bool) -> Result<()>,
{
    async fn demo_response(&self, reader: &mut (impl AsyncRead + Unpin)) -> String {
        let mut theme = Theme::default();
        match visit(reader, Some((&self.token, &self.gate.session)), &mut theme).await {
            Ok(Visit::Samples(enter)) => {
                let value = if enter {
                    self.gate.session.as_str()
                } else {
                    ""
                };
                let expire = if enter { "" } else { "; Max-Age=0" };
                response(
                    "303 See Other",
                    &format!(
                        "Location: /\r\nSet-Cookie: ms_samples={value}; Path=/; SameSite=Strict; HttpOnly{expire}\r\n"
                    ),
                    "",
                )
            }
            Ok(Visit::Setup) => {
                let issue = blocking::unblock(stack::setup_status).await;
                themed_response("200 OK", "", &dashboard::setup(theme, issue), theme)
            }
            // Keep the sample theme separate from a real browser preference.
            Ok(Visit::Page(Request::Action(Action::Theme(choice)))) => response(
                "303 See Other",
                &format!(
                    "Location: /settings\r\nSet-Cookie: ms_samples={}.{}; Path=/; SameSite=Strict; HttpOnly\r\n",
                    self.gate.session, choice.slug
                ),
                "",
            ),
            Ok(Visit::Page(req)) => self.ui(reader, req, Default::default(), theme).await,
            Ok(Visit::Press(node, ep)) => match self.gate.home.borrow_mut().press(node, ep) {
                Ok(()) => redirect("/"),
                Err(status) => response(status, "", ""),
            },
            Ok(Visit::Waiting) => response(FORBIDDEN, "", ""),
            Err(status) => themed_response(status, "", "", theme),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::Change;
    use futures_lite::io::Cursor;

    fn parse(text: &str) -> Parsed<Visit> {
        block_on(visit(
            &mut Cursor::new(text),
            Some(("demo-token", "selected")),
            &mut Theme::default(),
        ))
    }

    #[test]
    fn first_visit_is_setup_until_this_instance_is_selected() {
        let get = "GET / HTTP/1.1\r\nHost: localhost:5580\r\nCookie: ms_samples=old\r\n\r\n";
        assert!(matches!(parse(get), Ok(Visit::Setup)));
        assert!(matches!(
            parse(&get.replace("old", "selected")),
            Ok(Visit::Page(_))
        ));
        assert!(matches!(
            parse(&get.replace(" / ", " /demo ")),
            Ok(Visit::Samples(true))
        ));
        assert!(matches!(
            parse(&get.replace(" / ", " /setup ")),
            Ok(Visit::Samples(false))
        ));
        assert!(matches!(
            parse(&get.replace("localhost", "example.invalid")),
            Err(FORBIDDEN)
        ));
        let page = block_on(waiting_response(&mut Cursor::new(get), Setup::Missing));
        assert!(page.contains("Refresh: 5; url=/") && page.contains("No USB stick detected"));
        for private in [
            "ms_samples=",
            "login-code",
            "Try sample devices",
            "Closet light",
            "<form",
        ] {
            assert!(!page.contains(private));
        }
    }

    #[test]
    fn only_selected_same_origin_forms_can_touch_sample_devices() {
        let body = "csrf=demo-token&node=3&button=2";
        let press = format!(
            "POST /demo/press HTTP/1.1\r\nHost: localhost:5580\r\nOrigin: http://localhost:5580\r\n\
             Cookie: ms_samples=selected\r\nContent-Type: application/x-www-form-urlencoded\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        assert!(matches!(parse(&press), Ok(Visit::Press(3, 2))));
        for request in [
            press.replace("Origin: http://localhost:5580\r\n", ""),
            press.replace("Origin:", "Sec-Fetch-Site: cross-site\r\nOrigin:"),
            press.replace("selected", "previous"),
            press.replace("demo-token", "wrong-code"),
            press.replace("button=2", "node=2xx"),
        ] {
            assert!(parse(&request).is_err());
        }
        for path in [
            "/mcp",
            "/agent/claim",
            "/auth/create",
            "/login",
            "/pair",
            "/pair/photo",
            "/read",
            "/refresh",
            "/settings/slack",
            "/settings/script",
            "/device/report",
        ] {
            assert!(matches!(
                parse(&press.replace("/demo/press", path)),
                Err(FORBIDDEN)
            ));
        }
        let reply = block_on(waiting_response(&mut Cursor::new(press), Setup::Missing));
        assert!(reply.starts_with("HTTP/1.1 403"));
    }

    #[test]
    fn button_actions_and_pauses_do_not_escape_the_demo() {
        let mut home = Home::new();
        let power = |h: &Home| h.data.card(4).unwrap().outlets[0].1;
        let pause = Change::SetEnabled {
            key: home.data.rules[0].key(),
            enabled: false,
        };
        assert_eq!(home.manage(Action::Validate(pause.clone())), Outcome::Done);
        assert!(home.data.rules[0].enabled);
        assert_eq!(home.press(3, 1), Ok(()));
        assert_eq!(power(&home), Some(false));
        assert_eq!(home.manage(Action::Edit(pause.clone())), Outcome::Done);
        assert_eq!(home.press(3, 2), Ok(()));
        assert_eq!(power(&home), Some(false));
        assert!(matches!(
            home.manage(Action::Edit(pause)),
            Outcome::RuleIssue(_)
        ));
        assert!(home.press(4, 1).is_err() && home.press(3, 8).is_err());
        assert!(
            home.power(
                Target {
                    node: 3,
                    endpoint: 1
                },
                true
            )
            .is_err()
        );
        let fresh = Home::new();
        assert_eq!(power(&fresh), Some(true));
        assert!(fresh.data.rules[0].enabled);
    }
}
