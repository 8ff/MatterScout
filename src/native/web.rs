//! One request per connection. Only the dashboard accepts LAN traffic.
mod access;
mod agent;
pub(crate) mod demo;
pub(super) mod gateway;
pub(crate) mod migration;
mod photo;

use std::{
    cell::{Cell, RefCell},
    io::ErrorKind,
    net::{Ipv4Addr, Shutdown, TcpListener, TcpStream},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use async_io::{Async, Timer};
use futures_lite::{
    future::{or, yield_now},
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
};

use super::{
    dashboard::{self, Notice, Page, Snapshot, Survey, Theme},
    forms::{self, Action},
    mesh,
    settings::Operation,
};
use crate::rules::{Change, Key};
use zeroize::Zeroizing;

const MAX_HEAD: usize = 8192;
const MAX_FORM: usize = 4096;
// Percent-encoding UTF-8 labels and messages can triple their byte length.
const MAX_RULE_FORM: usize = 16 * 1024;
const MAX_DEVICE_FORM: usize = 32 * 1024;
const IO_LIMIT: Duration = Duration::from_secs(4);
pub(super) const MESH_LIVE_SECS: u64 = 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Done,
    Report(String),
    Busy,
    Rejected,
    StaleLabel,
    RuleIssue(String),
    SettingIssue(&'static str),
}

// Normal and live map requests share a 30-second cache for the same nodes.
// Live updates depend on browser requests. Paused maps only read the cache,
// and visiting a control page never dispatches a mesh survey.
// A battery device behind a remote router can take seconds to answer.
// Keep one survey running independently of the requesting browser so a slow
// read cannot tie up a page worker or be duplicated on refresh.
struct MeshCache {
    data: RefCell<Survey>,
    attempt: Cell<Option<Instant>>,
    nodes: RefCell<Vec<u64>>,
    queue: async_channel::Sender<async_channel::Sender<()>>,
    jobs: async_channel::Receiver<async_channel::Sender<()>>,
}

impl Default for MeshCache {
    fn default() -> Self {
        let (queue, jobs) = async_channel::bounded(1);
        Self {
            data: RefCell::default(),
            attempt: Cell::default(),
            nodes: RefCell::default(),
            queue,
            jobs,
        }
    }
}

impl MeshCache {
    async fn update(&self, nodes: Vec<u64>) {
        if self.data.borrow().loading
            || (self
                .attempt
                .get()
                .is_some_and(|at| at.elapsed() < Duration::from_secs(30))
                && *self.nodes.borrow() == nodes)
        {
            return;
        }
        let (done, wait) = async_channel::bounded(1);
        if self.queue.try_send(done).is_err() {
            return;
        }
        if *self.nodes.borrow() != nodes {
            self.data.replace(Survey::default());
        }
        self.data.borrow_mut().loading = true;
        self.nodes.replace(nodes);
        // Most direct surveys finish immediately. Longer ones return a
        // progress page which refreshes using the same shared result.
        let _ = deadline(Duration::from_millis(800), wait.recv()).await;
    }

    async fn process(
        &self,
        capture: impl AsyncFn(Vec<u64>, &dyn Fn(&mesh::Mesh)) -> Result<mesh::Mesh>,
    ) -> Result<()> {
        loop {
            let done = self.jobs.recv().await?;
            let started = std::time::SystemTime::now();
            let nodes = self.nodes.borrow().clone();
            // Take this before the early preview, which is part of the new
            // survey and must never be reported as a change in parentage.
            let previous_parents = self.data.borrow().parents();
            // On a cold visit show the router layout as soon as it arrives.
            // On refresh keep the previous, timestamped survey intact.
            let preview = |mesh: &mesh::Mesh| {
                let mut data = self.data.borrow_mut();
                if data.mesh.is_none() {
                    data.mesh = Some(mesh.clone());
                    data.captured = Some(started);
                    data.failed = false;
                }
                let _ = done.try_send(());
            };
            let result = Box::pin(capture(nodes, &preview)).await;
            self.attempt.set(Some(Instant::now()));
            let mut data = self.data.borrow_mut();
            data.loading = false;
            data.failed = result.is_err();
            if let Ok(mesh) = result {
                data.mesh = Some(mesh);
                data.previous_parents = previous_parents;
                data.captured = Some(started);
            }
            let _ = done.try_send(());
        }
    }
}

// The controller rechecks this identity and version under the storage lock.
fn current_rule(view: &Snapshot, key: &Key) -> bool {
    view.rules
        .iter()
        .any(|r| r.id == key.id && r.version == key.version)
}

fn redirect(path: &str) -> String {
    // All paths come from local templates and checked numeric IDs.
    response("303 See Other", &format!("Location: {path}\r\n"), "")
}

pub(super) async fn serve(
    capture: impl AsyncFn(Vec<u64>, &dyn Fn(&mesh::Mesh)) -> Result<mesh::Mesh>,
    manage: impl AsyncFn(Action) -> Outcome,
    view: impl Fn() -> Snapshot,
    power: impl AsyncFn(u64, u16, bool) -> Result<()>,
) -> Result<()> {
    let config = crate::listen::Config::read(std::path::Path::new("state"))?;
    let listener = Async::<TcpListener>::bind(([10, 0, 2, 100], 5580))
        .context("Cannot bind the dashboard in the Thread router namespace")?;
    let server = Server {
        view,
        manage,
        mesh: MeshCache::default(),
        reading: Cell::new(false),
        uploading: Cell::default(),
        power,
        gate: access::Gate::new("state"),
        token: random_hex(),
        busy: Cell::new(false),
    };
    // Custom ports have a separate browser-only listener. In particular, a
    // local TCP proxy for port 80 can never turn a LAN client into an agent.
    let handle = async |stream: &mut Async<TcpStream>| {
        let mut pending = None;
        let Ok(std::net::SocketAddr::V4(peer)) = stream.get_ref().peer_addr() else {
            return;
        };
        let scope = if stream
            .get_ref()
            .local_addr()
            .is_ok_and(|addr| addr.port() == 5581)
        {
            Scope::Custom(config.port)
        } else {
            Scope::live(
                *peer.ip(),
                if config.port == 5580 {
                    config.mode
                } else {
                    crate::listen::Mode::Local
                },
            )
        };
        let reply = server.request(stream, &mut pending, scope).await;
        if let Some(proof) = pending {
            // Reserve the delivery slot before the next yield.
            server.busy.set(true);
            let _slot = Slot(&server.busy);
            proof.send(stream, reply, &server.gate).await;
        } else {
            write_reply(stream, reply, IO_LIMIT).await;
        }
    };
    let custom = async {
        if config.port == 5580 {
            return std::future::pending().await;
        }
        let socket = Async::<TcpListener>::bind(([10, 0, 2, 100], 5581))
            .context("Cannot bind the custom dashboard listener")?;
        serve_ui(&socket, &handle).await
    };
    or(
        or(server.mesh.process(capture), gateway::automatic(&server)),
        or(serve_ui(&listener, &handle), custom),
    )
    .await
}

fn random_hex() -> String {
    format!("{:032x}", rand::random::<u128>())
}

struct Server<V, P, M, G = access::Gate> {
    manage: M,
    mesh: MeshCache,
    reading: Cell<bool>,
    uploading: Cell<bool>,
    view: V,
    power: P,
    gate: G,
    token: String,
    busy: Cell<bool>,
}

/// Keep the other workers free to serve pages while exactly one command is
/// pending. Release the slot even if the command future gets cancelled.
struct Slot<'a>(&'a Cell<bool>);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

async fn deadline<T>(duration: Duration, task: impl Future<Output = T>) -> Option<T> {
    or(async { Some(task.await) }, async {
        Timer::after(duration).await;
        None
    })
    .await
}

async fn write_reply(
    stream: &mut (impl AsyncWrite + Unpin),
    reply: String,
    timeout: Duration,
) -> bool {
    let reply = Zeroizing::new(reply);
    matches!(
        deadline(timeout, stream.write_all(reply.as_bytes())).await,
        Some(Ok(()))
    )
}

async fn serve_pages(
    listener: &Async<TcpListener>,
    handle: impl AsyncFn(&mut Async<TcpStream>) -> String,
) -> Result<()> {
    serve_ui(listener, async |stream| {
        let reply = handle(stream).await;
        write_reply(stream, reply, IO_LIMIT).await;
    })
    .await
}

async fn serve_ui(
    listener: &Async<TcpListener>,
    handle: impl AsyncFn(&mut Async<TcpStream>),
) -> Result<()> {
    let pair = || or(worker(listener, &handle), worker(listener, &handle));
    or(pair(), pair()).await
}

// A rejected form may still be arriving when we send the error page.
// Closing a socket with unread bytes can reset TCP and discard that page.
// Send EOF first, then discard at most one normal form for a short time.
// Never parse the remaining bytes as another command.
async fn finish_connection(stream: &mut Async<TcpStream>) {
    if stream.get_ref().shutdown(Shutdown::Write).is_err() {
        return;
    }
    let _ = deadline(Duration::from_millis(100), async {
        let mut rest = stream.take(MAX_DEVICE_FORM as u64);
        let mut scratch = Zeroizing::new([0_u8; 1024]);
        while let Ok(1..) = rest.read(&mut scratch[..]).await {}
    })
    .await;
}

async fn worker(
    listener: &Async<TcpListener>,
    handle: &impl AsyncFn(&mut Async<TcpStream>),
) -> Result<()> {
    loop {
        let mut stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::ConnectionAborted
                        | ErrorKind::ConnectionReset
                        | ErrorKind::Interrupted
                ) =>
            {
                yield_now().await;
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        // Never retry a command or stop serving if a browser disconnects.
        handle(&mut stream).await;
        finish_connection(&mut stream).await;
        yield_now().await;
    }
}

impl<V, P, M> Server<V, P, M>
where
    M: AsyncFn(Action) -> Outcome,
    V: Fn() -> Snapshot,
    P: AsyncFn(u64, u16, bool) -> Result<()>,
{
    #[cfg(test)]
    async fn handle(&self, reader: &mut (impl AsyncRead + Unpin)) -> String {
        self.request(reader, &mut None, Scope::Local).await
    }

    async fn request(
        &self,
        reader: &mut (impl AsyncRead + Unpin),
        pending: &mut Option<migration::Delivery>,
        scope: Scope,
    ) -> String {
        let mut theme = Theme::default();
        let incoming = deadline(
            IO_LIMIT,
            read_themed(reader, &self.gate, &self.token, &mut theme, scope),
        )
        .await;
        let response =
            |status, extra: &str, html: &str| themed_response(status, extra, html, theme);
        // Do not accept another UI or HTTP agent command between the last
        // snapshot comparison and the service manager stopping this process.
        // If the host job fails, allow the owner back in after the stop timeout.
        if self
            .gate
            .moving
            .get()
            .is_some_and(|at| at.elapsed() < Duration::from_secs(120))
        {
            return response(
                "503 Service Unavailable",
                "Retry-After: 120\r\n",
                "<p>Gateway shutdown in progress.</p>",
            );
        }
        let (request, access) = match incoming {
            Some(Ok(Incoming::Ui(request, view))) => (request, view),
            Some(Ok(Incoming::Reply(reply))) => return reply,
            Some(Ok(Incoming::Claim(hash))) => {
                return agent::claim(self.gate.store.clone(), hash).await;
            }
            Some(Ok(Incoming::Mcp(post))) => return super::mcp::http(*post).await,
            Some(Ok(Incoming::Gateway(operation, owner))) => {
                let view = (self.view)();
                if view.preview || view.demo {
                    return response(FORBIDDEN, "", "");
                }
                if view.pairing.running()
                    || self.uploading.get()
                    || self.reading.get()
                    || self.busy.replace(true)
                {
                    return response(
                        "409 Conflict",
                        "",
                        &dashboard::gateway::render(
                            theme,
                            &self.token,
                            dashboard::gateway::ResultPage::Problem(
                                "Wait for the current operation to finish, then try again.",
                            ),
                        ),
                    );
                }
                let _slot = Slot(&self.busy);
                return operation
                    .execute(&self.gate, owner, &self.token, theme)
                    .await;
            }
            Some(Ok(Incoming::Export(export))) => {
                let view = (self.view)();
                if view.preview || view.demo {
                    return response(FORBIDDEN, "", "");
                }
                if view.pairing.running()
                    || self.uploading.get()
                    || self.reading.get()
                    || self.busy.replace(true)
                {
                    return migration::export_error(
                        theme,
                        "Wait for the current operation to finish, then try again.",
                    );
                }
                let _slot = Slot(&self.busy);
                self.gate.saved.set(None);
                return export.download(&self.gate, theme, pending).await;
            }
            Some(Ok(Incoming::Change(change))) => {
                if matches!(
                    change,
                    access::Change::Create { .. }
                        | access::Change::Revoke { .. }
                        | access::Change::ExistingKey { .. }
                        | access::Change::BrowserCode(_)
                        | access::Change::LogoutAll(_)
                ) && (self.view)().preview
                {
                    return response(FORBIDDEN, "", "");
                }
                return self.gate.apply(change, theme).await;
            }
            Some(Err(status)) => return response(status, "", ""),
            None => return response("408 Request Timeout", "", ""),
        };
        self.ui(reader, request, access, theme).await
    }
}

impl<V, P, M, G> Server<V, P, M, G>
where
    M: AsyncFn(Action) -> Outcome,
    V: Fn() -> Snapshot,
    P: AsyncFn(u64, u16, bool) -> Result<()>,
{
    async fn pair_photo(
        &self,
        reader: &mut (impl AsyncRead + Unpin),
        mut photo: photo::Upload,
        decode: photo::Decode,
    ) -> String {
        let view = (self.view)();
        if view.preview {
            return response(FORBIDDEN, "", "");
        }
        if view.pairing.running() {
            return redirect("/pair/status");
        }
        if self.uploading.replace(true) {
            return redirect("/pair?result=busy");
        }
        let _slot = Slot(&self.uploading);
        match deadline(Duration::from_secs(45), photo.receive(reader)).await {
            Some(Ok(())) => {}
            Some(Err(status)) => return response(status, "", ""),
            None => return response("408 Request Timeout", "", ""),
        }
        let code = match photo.decode(&self.token, decode).await {
            Ok(Some(code)) => code,
            Err(FORBIDDEN) => return response(FORBIDDEN, "", ""),
            _ => return redirect("/pair?result=photo"),
        };
        match (self.manage)(Action::Pair(code)).await {
            Outcome::Done => redirect("/pair/status"),
            Outcome::Rejected
            | Outcome::Report(_)
            | Outcome::StaleLabel
            | Outcome::RuleIssue(_)
            | Outcome::SettingIssue(_) => redirect("/pair?result=invalid"),
            Outcome::Busy => redirect("/pair?result=busy"),
        }
    }

    async fn ui(
        &self,
        reader: &mut (impl AsyncRead + Unpin),
        request: Request,
        access: super::auth::View,
        theme: Theme,
    ) -> String {
        let response =
            |status, extra: &str, html: &str| themed_response(status, extra, html, theme);
        let snapshot = || Snapshot {
            theme,
            access: access.clone(),
            ..(self.view)()
        };
        match request {
            Request::Upload(photo) => self.pair_photo(reader, photo, super::qr::read).await,
            Request::Page {
                section,
                notice,
                refresh_paused,
            } => {
                let mut snapshot = snapshot();
                if let Page::Device(id) | Page::DeviceEvents(id) | Page::EventFilters(Some(id)) =
                    section
                    && snapshot.card(id).is_none()
                {
                    return response("404 Not Found", "", "");
                }
                let survey = if matches!(section, Page::Mesh | Page::LiveMesh) {
                    if !refresh_paused && !snapshot.demo {
                        let nodes = snapshot
                            .cards
                            .iter()
                            .filter(|c| !c.pending)
                            .map(|c| c.node)
                            .collect();
                        self.mesh.update(nodes).await;
                        snapshot = (self.view)();
                    }
                    Some(self.mesh.data.borrow())
                } else {
                    None
                };
                snapshot.theme = theme;
                snapshot.refresh_paused = refresh_paused;
                let html =
                    dashboard::render(section, &snapshot, &self.token, notice, survey.as_deref());
                let mesh_loading = survey.as_deref().is_some_and(|s| s.loading);
                let dynamic_refresh;
                let refresh = match section {
                    _ if refresh_paused || (snapshot.demo && section == Page::LiveMesh) => "",
                    Page::DeviceEvents(node) => {
                        dynamic_refresh = format!("Refresh: 3; url=/events/{node}\r\n");
                        &dynamic_refresh
                    }
                    Page::Devices => "Refresh: 12; url=/\r\n",
                    Page::Events => "Refresh: 3; url=/events\r\n",
                    Page::Pair | Page::Progress if snapshot.pairing.running() => {
                        "Refresh: 2; url=/pair/status\r\n"
                    }
                    Page::Mesh if mesh_loading => "Refresh: 3; url=/mesh\r\n",
                    Page::LiveMesh => {
                        let seconds = if mesh_loading { 3 } else { MESH_LIVE_SECS };
                        dynamic_refresh = format!("Refresh: {seconds}; url=/mesh?refresh=live\r\n");
                        &dynamic_refresh
                    }
                    _ => "",
                };
                response("200 OK", refresh, &html)
            }
            Request::Action(Action::Theme(theme)) => {
                if (self.view)().preview {
                    return response(FORBIDDEN, "", "");
                }
                response(
                    "303 See Other",
                    &format!(
                        "Location: /settings\r\nSet-Cookie: gw_theme={}; Max-Age=31536000; Path=/; SameSite=Strict; HttpOnly\r\n",
                        theme.slug
                    ),
                    "",
                )
            }
            Request::Action(Action::Settings(edit)) => {
                if (self.view)().preview {
                    return response(FORBIDDEN, "", "");
                }
                let result = match &edit.operation {
                    Operation::Save { .. } => "saved",
                    Operation::Pause => "paused",
                    Operation::Resume => "resumed",
                    Operation::Remove => "removed",
                    Operation::Test => "tested",
                };
                let issue = match Box::pin((self.manage)(Action::Settings(edit))).await {
                    Outcome::Done => {
                        return redirect(&format!("/settings?result={result}#notifications"));
                    }
                    // An ambiguous test must never be resubmitted on refresh.
                    Outcome::SettingIssue(_) if result == "tested" => {
                        return redirect("/settings?result=testfailed#notifications");
                    }
                    Outcome::SettingIssue(error) => error,
                    _ => {
                        "Could not complete the request. Review the current destination before trying again."
                    }
                };
                response(
                    "422 Unprocessable Content",
                    "",
                    &dashboard::render(
                        Page::Settings,
                        &snapshot(),
                        &self.token,
                        Some(Notice::Warning(issue)),
                        None,
                    ),
                )
            }
            Request::Action(Action::Compose(form)) => {
                let view = snapshot();
                if view.preview {
                    return response(FORBIDDEN, "", "");
                }
                let directory = super::authoring::Directory::new(&view.cards);
                let Some(editor) =
                    dashboard::builder::Editor::new(&view, &directory, &form, &self.token)
                else {
                    return redirect("/rules?result=draft-changed");
                };
                let Some(values) = &form.effects else {
                    return response("200 OK", "", &editor.actions(None));
                };
                let retry = |problem: &str| {
                    response(
                        "422 Unprocessable Content",
                        "",
                        &editor.actions(Some(problem)),
                    )
                };
                let text = match editor.draft(values) {
                    Ok(text) => text,
                    Err(error) => return retry(&error.to_string()),
                };
                let change =
                    match directory.json_change(&text, form.key.clone(), Some(&form.catalog)) {
                        Ok(change) => change,
                        Err(error) => return retry(&error.to_string()),
                    };
                let explanation = directory.preview(&change, &view.rules);
                match Box::pin((self.manage)(Action::Validate(change))).await {
                    Outcome::Done => match explanation {
                        Some((summary, warnings)) => {
                            response("200 OK", "", &editor.preview(&text, &summary, &warnings))
                        }
                        None => retry("Could not describe the proposed rule."),
                    },
                    Outcome::Busy => retry("The gateway is busy. Try again in a moment."),
                    Outcome::RuleIssue(problem) => retry(&problem),
                    _ => retry("Could not check the rule. Reopen Rules and try again."),
                }
            }
            Request::Action(Action::Json {
                key,
                text,
                check,
                catalog,
            }) => {
                let view = snapshot();
                if view.preview {
                    return response(FORBIDDEN, "", "");
                }
                let directory = super::authoring::Directory::new(&view.cards);
                // A rejected stale draft must not adopt the newer catalog.
                // Otherwise clicking Save twice could target a renamed plug.
                let original_catalog = catalog.as_deref().unwrap_or_default();
                let retry = |problem: &str| {
                    response(
                        "422 Unprocessable Content",
                        "",
                        &dashboard::rule_feedback(
                            &view,
                            &self.token,
                            key.as_ref(),
                            &text,
                            original_catalog,
                            Err(problem),
                        ),
                    )
                };
                if view.labels_error {
                    return retry(
                        "Device names are unavailable. Check the gateway log and reload Rules before saving.",
                    );
                }
                if view.rules_error {
                    return retry(
                        "Could not read saved rules. Check the gateway log before retrying.",
                    );
                }
                if key.as_ref().is_some_and(|old| !current_rule(&view, old)) {
                    return retry(
                        "This rule changed or is unavailable. Copy any edits you need, then reopen the latest rule.",
                    );
                }
                let change = match directory.json_change(&text, key.clone(), catalog.as_deref()) {
                    Ok(change) => change,
                    Err(error) => return retry(&error.to_string()),
                };
                let explanation = directory.preview(&change, &view.rules);
                let action = if check {
                    Action::Validate(change)
                } else {
                    Action::Edit(change)
                };
                match Box::pin((self.manage)(action)).await {
                    Outcome::Done if check => response(
                        "200 OK",
                        "",
                        &dashboard::rule_feedback(
                            &view,
                            &self.token,
                            key.as_ref(),
                            &text,
                            original_catalog,
                            explanation.ok_or("Could not describe the proposed rule."),
                        ),
                    ),
                    Outcome::Done => redirect("/rules?result=saved"),
                    Outcome::Busy => retry("The gateway is busy. Try again in a moment."),
                    Outcome::RuleIssue(problem) => retry(&problem),
                    Outcome::SettingIssue(_) | Outcome::StaleLabel | Outcome::Report(_) => {
                        retry("Could not verify the requested action.")
                    }
                    Outcome::Rejected => retry(
                        "Could not confirm the change. Check for duplicate rules, recent edits and incompatible endpoints.",
                    ),
                }
            }
            Request::Action(Action::Report(node)) => {
                let view = (self.view)();
                if view.preview || view.card(node).is_none_or(|card| card.pending) {
                    return response(FORBIDDEN, "", "");
                }
                let busy = || redirect(&format!("/device/{node}?result=busy"));
                if self.reading.replace(true) {
                    return busy();
                }
                let _slot = Slot(&self.reading);
                // The preview and its local download use one response. Never
                // collect a second report when the user clicks Download.
                match Box::pin((self.manage)(Action::Report(node))).await {
                    Outcome::Report(text) => {
                        if let Some(html) = dashboard::support_report(theme, node, &text) {
                            return response("200 OK", "", &html);
                        }
                    }
                    Outcome::Busy => return busy(),
                    _ => {}
                }
                redirect(&format!("/device/{node}?result=reportfailed"))
            }
            Request::Action(action) => {
                let view = (self.view)();
                if view.preview {
                    return response(FORBIDDEN, "", "");
                }
                // A posted node must still belong to this gateway. The controller
                // validates endpoint capabilities again before writes or edits.
                let (base, ok, failed) = match &action {
                    Action::Pair(_) => ("/pair".to_owned(), "", "invalid"),
                    Action::Edit(change) => {
                        let (key, saved) = match change {
                            Change::Delete { key } => (key, "removed"),
                            Change::SetEnabled { key, enabled } => {
                                (key, if *enabled { "resumed" } else { "paused" })
                            }
                            // Only the JSON editor can create or replace a rule.
                            _ => return response(BAD, "", ""),
                        };
                        if view.rules_error || !current_rule(&view, key) {
                            return redirect("/rules?result=conflict");
                        }
                        ("/rules".to_owned(), saved, "conflict")
                    }
                    Action::Power(..)
                    | Action::Theme(_)
                    | Action::Report(_)
                    | Action::Settings(_)
                    | Action::Compose(_)
                    | Action::Json { .. }
                    | Action::Validate(_) => unreachable!(),
                    Action::Rename { node, .. } | Action::Read(node) | Action::Refresh(node) => {
                        let Some(card) = view.card(*node) else {
                            return response(FORBIDDEN, "", "");
                        };
                        let (ok, failed) = match &action {
                            Action::Read(_) if card.pending => return response(FORBIDDEN, "", ""),
                            Action::Read(_) => ("read", "readfailed"),
                            Action::Refresh(_) => ("refreshed", "refreshfailed"),
                            _ => ("saved", "invalid"),
                        };
                        (format!("/device/{node}"), ok, failed)
                    }
                };
                let pair = matches!(action, Action::Pair(_));
                // The worker for a long read cannot tie up another browser
                // worker with the same work. Controls and events stay usable.
                let _read = if matches!(action, Action::Read(_) | Action::Refresh(_)) {
                    if self.reading.replace(true) {
                        return redirect(&format!("{base}?result=busy"));
                    }
                    Some(Slot(&self.reading))
                } else {
                    None
                };
                let outcome = Box::pin((self.manage)(action)).await;
                let result = match outcome {
                    Outcome::Done if pair => return redirect("/pair/status"),
                    Outcome::Done => ok,
                    Outcome::Busy => "busy",
                    Outcome::StaleLabel => "renamed",
                    Outcome::RuleIssue(problem) if base == "/rules" && ok == "resumed" => {
                        return response(
                            "422 Unprocessable Content",
                            "",
                            &dashboard::render(
                                Page::Rules,
                                &snapshot(),
                                &self.token,
                                Some(Notice::Warning(&problem)),
                                None,
                            ),
                        );
                    }
                    Outcome::Rejected
                    | Outcome::RuleIssue(_)
                    | Outcome::SettingIssue(_)
                    | Outcome::Report(_) => failed,
                };
                redirect(&format!("{base}?result={result}"))
            }
            Request::Power(node, endpoint, on) => {
                let Snapshot { cards, preview, .. } = (self.view)();
                if preview {
                    return response(FORBIDDEN, "", "");
                }
                // A device can lose its subscription between render and submit.
                // Only known power controls get the helpful redirect. Unknown targets
                // and read-only previews still reject the command outright.
                let available = cards.iter().find(|c| c.node == node).and_then(|card| {
                    card.outlets
                        .iter()
                        .find(|(ep, _)| *ep == endpoint)
                        .map(|(_, state)| card.online && state.is_some())
                });
                match available {
                    None => return response(FORBIDDEN, "", ""),
                    Some(false) => {
                        return response("303 See Other", "Location: /?result=unavailable\r\n", "");
                    }
                    Some(true) => {}
                }
                if self.busy.replace(true) {
                    return response("303 See Other", "Location: /?result=busy\r\n", "");
                }
                let _slot = Slot(&self.busy);
                // Allocate the potentially large Matter exchange only for the
                // request that will actually make a change.
                let command = Box::pin((self.power)(node, endpoint, on));
                let result = deadline(Duration::from_secs(75), command).await;
                let location = match result {
                    Some(Ok(())) => "Location: /?result=updated\r\n",
                    _ => "Location: /?result=unconfirmed\r\n",
                };
                response("303 See Other", location, "")
            }
        }
    }
}

// A single style element has a per-response nonce independent of the form token.
fn response(status: &'static str, extra: &str, html: &str) -> String {
    themed_response(status, extra, html, Theme::default())
}

fn themed_response(status: &'static str, extra: &str, html: &str, theme: Theme) -> String {
    let problem;
    let html = if html.is_empty() && (status.starts_with('4') || status.starts_with('5')) {
        problem = dashboard::problem(status, theme);
        problem.as_str()
    } else {
        html
    };
    let nonce = random_hex();
    let body = html.replacen("<style>", &format!(r#"<style nonce="{nonce}">"#), 1);
    format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\n{extra}\
         Content-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nReferrer-Policy: same-origin\r\n\
         X-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\n\
         Cross-Origin-Resource-Policy: same-origin\r\n\
         Content-Security-Policy: default-src 'none'; style-src 'nonce-{nonce}'; \
         base-uri 'none'; frame-ancestors 'none'; form-action 'self'\r\n\r\n{body}",
        body.len()
    )
}

#[derive(Debug, PartialEq, Eq)]
enum Request {
    Page {
        section: Page,
        notice: Option<Notice<'static>>,
        refresh_paused: bool,
    },
    Action(Action),
    Power(u64, u16, bool),
    Upload(photo::Upload),
}

enum Incoming {
    Ui(Request, super::auth::View),
    Change(access::Change),
    Claim(super::auth::Digest),
    Mcp(Box<agent::Post>),
    Export(migration::Export),
    Gateway(gateway::Operation, super::auth::Digest),
    Reply(String),
}

type Parsed<T> = Result<T, &'static str>;
const BAD: &str = "400 Bad Request";
const FORBIDDEN: &str = "403 Forbidden";

fn unique<'a>(headers: &[httparse::Header<'a>], key: &str) -> Parsed<Option<&'a str>> {
    let mut matches = headers.iter().filter(|h| h.name.eq_ignore_ascii_case(key));
    let Some(header) = matches.next() else {
        return Ok(None);
    };
    if matches.next().is_some() {
        return Err(BAD);
    }
    std::str::from_utf8(header.value).map(Some).map_err(|_| BAD)
}

#[cfg(test)]
async fn read_request(reader: &mut (impl AsyncRead + Unpin), token: &str) -> Parsed<Request> {
    match read_themed(
        reader,
        &access::Gate::fixture(),
        token,
        &mut Theme::default(),
        Scope::Local,
    )
    .await?
    {
        Incoming::Ui(request, _) => Ok(request),
        _ => Err(BAD),
    }
}

// The launchers pin the slirp4netns port handler, which preserves client IPs
// and maps host loopback to the gateway of our fixed 10.0.2.0/24 subnet.
// Never infer a local peer from Host or a forwarding header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    Local,
    Dashboard,
    Custom(u16),
    Status,
    Denied,
}

impl Scope {
    fn live(peer: Ipv4Addr, mode: crate::listen::Mode) -> Self {
        if peer.is_loopback() || peer == Ipv4Addr::new(10, 0, 2, 2) {
            Self::Local
        } else if mode == crate::listen::Mode::All {
            Self::Dashboard
        } else {
            Self::Denied
        }
    }

    fn accepts(self, host: &str) -> bool {
        let (name, port) = match host.split_once(':') {
            Some((name, port)) => match port.parse::<u16>() {
                Ok(n) if n != 0 && n.to_string() == port => (name, n),
                _ => return false,
            },
            None => (host, 80),
        };
        let local = matches!(name, "127.0.0.1" | "localhost");
        let numeric = name.parse::<Ipv4Addr>().is_ok_and(|ip| {
            !ip.is_loopback() && !ip.is_unspecified() && !ip.is_multicast() && !ip.is_broadcast()
        });
        match self {
            Self::Denied => false,
            Self::Status => local || numeric,
            Self::Local => port == 5580 && local,
            Self::Dashboard => port == 5580 && numeric,
            Self::Custom(expected) => port == expected && (local || numeric),
        }
    }
}

// All listeners enforce the same bounded HTTP/1.1 envelope.
struct Head<'h, 'b> {
    req: httparse::Request<'h, 'b>,
    initial: &'b [u8],
    end: usize,
    used: usize,
    len: usize,
}

// Reserve the largest form before reading cookies. Growing the body must
// never free a copy of a request header before Zeroizing can clear it.
fn request_buffer() -> Zeroizing<Vec<u8>> {
    let mut buf = Vec::with_capacity(MAX_HEAD + MAX_DEVICE_FORM);
    buf.resize(MAX_HEAD, 0);
    Zeroizing::new(buf)
}

async fn read_head<'h, 'b>(
    reader: &mut (impl AsyncRead + Unpin),
    buf: &'b mut [u8],
    headers: &'h mut [httparse::Header<'b>],
    theme: &mut Theme,
    scope: Scope,
) -> Parsed<Head<'h, 'b>> {
    // Limit the whole header even when the client sends only one byte at
    // a time. Search just the newly received bytes and the delimiter overlap.
    let mut used: usize = 0;
    let end = loop {
        if used == MAX_HEAD {
            return Err(BAD);
        }
        let start = used.saturating_sub(3);
        let n = reader.read(&mut buf[used..]).await.map_err(|_| BAD)?;
        if n == 0 {
            return Err(BAD);
        }
        used += n;
        if let Some(at) = buf[start..used].windows(4).position(|w| w == b"\r\n\r\n") {
            break start + at + 4;
        }
    };
    let mut req = httparse::Request::new(headers);
    if req.parse(&buf[..end]) != Ok(httparse::Status::Complete(end)) || req.version != Some(1) {
        return Err(BAD);
    }
    let header = |key| unique(req.headers, key);
    let cookies = header("Cookie")?;
    if let Some(palette) = cookies.and_then(|cookies| {
        cookies
            .split(';')
            .find_map(|pair| Theme::parse(pair.trim().strip_prefix("gw_theme=")?))
    }) {
        *theme = palette;
    }
    let host = header("Host")?
        .filter(|value| scope.accepts(value))
        .ok_or(FORBIDDEN)?;
    for name in ["Transfer-Encoding", "Content-Encoding", "Expect"] {
        if header(name)?.is_some() {
            return Err(BAD);
        }
    }
    let len: usize = decimal(header("Content-Length")?.unwrap_or("0"))?;
    let origin = header("Origin")?;
    // Browsers omit the default HTTP port when serializing Origin.
    let origin_host = host.strip_suffix(":80").unwrap_or(host);
    if origin.is_some_and(|s| s.strip_prefix("http://") != Some(origin_host)) {
        return Err(FORBIDDEN);
    }
    Ok(Head {
        initial: &buf[end..used],
        req,
        end,
        used,
        len,
    })
}

// read_head has already checked any supplied Origin against the exact host.
// Browser form submissions also require that header to be present.
fn browser_post(headers: &[httparse::Header<'_>]) -> Parsed<()> {
    if unique(headers, "Origin")?.is_none()
        || unique(headers, "Sec-Fetch-Site")?.is_some_and(|s| s != "same-origin")
    {
        return Err(FORBIDDEN);
    }
    Ok(())
}

async fn read_themed(
    reader: &mut (impl AsyncRead + Unpin),
    gate: &access::Gate,
    token: &str,
    theme: &mut Theme,
    scope: Scope,
) -> Parsed<Incoming> {
    let mut buf = request_buffer();
    let mut headers = [httparse::EMPTY_HEADER; 48];
    let Head {
        initial,
        req,
        end,
        used,
        len,
    } = read_head(reader, &mut buf, &mut headers, theme, scope).await?;
    if scope != Scope::Local && matches!(req.path, Some("/mcp" | "/agent" | "/agent/claim")) {
        return Err(FORBIDDEN);
    }
    let header = |key| unique(req.headers, key);
    let cookies = header("Cookie")?;
    if matches!(req.path, Some("/agent" | "/agent/claim")) {
        if len != 0 || used != end {
            return Err(BAD);
        }
        return if req.path == Some("/agent") {
            Ok(agent::guide(req.method.ok_or(BAD)?))
        } else {
            agent::exchange(&req)
        };
    }
    if req.path == Some("/mcp") {
        return agent::read(gate, reader, &req, len, initial).await;
    }
    let path = match (req.method, req.path) {
        (Some("GET"), Some(path)) if len == 0 && used == end => {
            let next = match path {
                "/login" => "/",
                "/settings/access" => "/settings",
                _ => path,
            };
            let request = page(next)?;
            return match gate.browser(cookies).await? {
                None => Ok(Incoming::Reply(gate.sign_in(*theme, next, None))),
                Some(_) if path == "/login" => Ok(Incoming::Reply(redirect("/"))),
                // A direct link to the current fragment only scrolls the page.
                // Go through a different path to re-read claims and expirations.
                Some(_) if path == "/settings/access" => {
                    Ok(Incoming::Reply(redirect("/settings#agents")))
                }
                Some(browser) => Ok(Incoming::Ui(request, browser.view)),
            };
        }
        (
            Some("POST"),
            Some(
                path @ ("/power" | "/device" | "/device/report" | "/pair" | "/pair/photo"
                | "/rules/compose" | "/rules/draft" | "/rules/json" | "/rules/enable"
                | "/rules/remove" | "/read" | "/refresh" | "/settings/theme"
                | "/settings/slack" | "/settings/script" | "/login" | "/auth/logout"
                | "/auth/create" | "/auth/invite" | "/auth/revoke" | "/auth/browser"
                | "/auth/logout-all" | "/auth/add-key" | "/backup/export" | "/pair/scan"
                | "/gateway/status" | "/gateway/check" | "/gateway/install"
                | "/gateway/stop" | "/gateway/automatic" | "/gateway/listen"),
            ),
        ) => path.to_owned(),
        _ => return Err(BAD),
    };
    browser_post(req.headers)?;
    let expired = || {
        Incoming::Reply(gate.sign_in(
            *theme,
            "/",
            Some("Please sign in again. Your request was not applied."),
        ))
    };
    if path == "/pair/photo" {
        let Some(browser) = gate.browser(cookies).await? else {
            return Ok(expired());
        };
        let upload = photo::Upload::new(header("Content-Type")?.ok_or(BAD)?, len, initial)?;
        return Ok(Incoming::Ui(Request::Upload(upload), browser.view));
    }
    let form_limit = match path.as_str() {
        "/rules/json" | "/rules/draft" => MAX_RULE_FORM,
        "/device" => MAX_DEVICE_FORM, // 64 button labels with percent-encoded UTF-8
        _ => MAX_FORM,
    };
    if header("Content-Type")? != Some("application/x-www-form-urlencoded")
        || !(1..=form_limit).contains(&len)
        || used - end > len
    {
        return Err(BAD);
    }
    let cookies = cookies.map(|s| Zeroizing::new(s.to_owned()));
    buf.resize(end + len, 0);
    reader.read_exact(&mut buf[used..]).await.map_err(|_| BAD)?;
    let body = std::str::from_utf8(&buf[end..]).map_err(|_| BAD)?;
    if path == "/login" {
        return gate.login_form(body).map(Incoming::Change);
    }
    let Some(browser) = gate.browser(cookies.as_ref().map(|s| s.as_str())).await? else {
        return Ok(expired());
    };
    if path.starts_with("/auth/") {
        return browser.change(&path, body, token).map(Incoming::Change);
    }
    if path == "/backup/export" {
        return migration::Export::parse(body, token, browser.session).map(Incoming::Export);
    }
    if path == "/pair/scan" || path.starts_with("/gateway/") {
        let operation = gateway::Operation::parse(&path, body, token)?;
        return Ok(Incoming::Gateway(operation, browser.session));
    }
    let request = match forms::parse(&path, body, token)? {
        Action::Power(id, ep, state) => Request::Power(id, ep, state),
        action => Request::Action(action),
    };
    Ok(Incoming::Ui(request, browser.view))
}

fn decimal<T: std::str::FromStr>(input: &str) -> Parsed<T> {
    if !input.bytes().all(|b| b.is_ascii_digit()) {
        return Err(BAD);
    }
    input.parse().map_err(|_| BAD)
}

fn page(path: &str) -> Parsed<Request> {
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let mut section = match path {
        "/" => Page::Devices,
        "/pair" => Page::Pair,
        "/pair/status" => Page::Progress,
        "/mesh" => Page::Mesh,
        "/rules" => Page::Rules,
        "/settings" => Page::Settings,
        "/events" => Page::Events,
        path if path.starts_with("/events/") => {
            Page::DeviceEvents(decimal(&path[8..]).map_err(|_| "404 Not Found")?)
        }
        _ => {
            let id = path.strip_prefix("/device/").ok_or("404 Not Found")?;
            Page::Device(decimal(id).map_err(|_| "404 Not Found")?)
        }
    };
    let mut refresh_paused = query == "refresh=paused";
    let notice = match (section, query) {
        (_, "") => None,
        (Page::Mesh, "refresh=live") => {
            section = Page::LiveMesh;
            None
        }
        (
            Page::Events | Page::DeviceEvents(_),
            "filter=choose" | "filter=choose&refresh=paused",
        ) => {
            refresh_paused = query == "filter=choose&refresh=paused";
            section = Page::EventFilters(match section {
                Page::DeviceEvents(id) => Some(id),
                _ => None,
            });
            None
        }
        (Page::Devices | Page::Events | Page::DeviceEvents(_) | Page::Mesh, _)
            if refresh_paused =>
        {
            None
        }
        (Page::Devices, "result=updated") => Some(Notice::Confirmed("Power change confirmed.")),
        (Page::Devices, "result=unconfirmed") => Some(Notice::Warning(
            "Power change unconfirmed. Check the device before retrying.",
        )),
        (Page::Devices, "result=busy") => Some(Notice::Warning(
            "Another power change is in progress. This request was not sent. Check the device’s power state before trying again.",
        )),
        (Page::Devices, "result=unavailable") => Some(Notice::Warning(
            "The device is unavailable. No command was sent. Try again when its power state returns.",
        )),
        (Page::Device(_), "result=saved") => Some(Notice::Confirmed("Device settings saved.")),
        (Page::Device(_), "result=renamed") => Some(Notice::Warning(
            "Device settings changed in another tab. Review the current labels below and try again.",
        )),
        (Page::Device(_), "result=invalid") => Some(Notice::Warning(
            "Could not save the changes. Check the name and room lengths, unique button names and gateway storage.",
        )),
        (Page::Device(_), "result=read") => Some(Notice::Confirmed("Direct reading updated.")),
        (Page::Device(_), "result=refreshed") => {
            Some(Notice::Confirmed("Device endpoints verified."))
        }
        (Page::Device(_), "result=refreshfailed") => Some(Notice::Warning(
            "Discovery incomplete. Wake the device and try again. An interrupted setup may need 4 minutes 5 seconds before recovery.",
        )),
        (Page::Device(_), "result=readfailed") => Some(Notice::Warning(
            "Could not read this device. Check that it is awake and connected. Any earlier reading is unchanged.",
        )),
        (Page::Device(_), "result=reportfailed") => Some(Notice::Warning(
            "Could not prepare the support report. Wake the device, check its connection and try again. You can also request support with a description alone.",
        )),
        (Page::Pair, "result=invalid") => Some(Notice::Warning(
            "Check the Matter setup number or MT: text. The device must support Bluetooth setup and Thread.",
        )),
        (Page::Pair, "result=photo") => Some(Notice::Warning(
            "Could not read a single Matter QR code. Crop the photo around one QR label and try again, or enter the setup code.",
        )),
        (Page::Settings, "result=access") => Some(Notice::AccessWarning(
            "Could not confirm this change. Check the list of agents before trying again.",
        )),
        (Page::Settings, "result=saved") => Some(Notice::Confirmed(
            "Notification settings saved. No test was sent.",
        )),
        (Page::Settings, "result=paused") => Some(Notice::Confirmed(
            "Destination paused. Power actions are unchanged.",
        )),
        (Page::Settings, "result=resumed") => {
            Some(Notice::Confirmed("Destination enabled for future events."))
        }
        (Page::Settings, "result=removed") => Some(Notice::Confirmed(
            "Destination removed. Saved rules are unchanged.",
        )),
        (Page::Settings, "result=testfailed") => Some(Notice::Warning(
            "Test delivery unconfirmed. Check the saved destination and its latest status before trying again.",
        )),
        (Page::Settings, "result=tested") => Some(Notice::Confirmed("Test delivery confirmed.")),
        (Page::Rules, "result=saved") => Some(Notice::Confirmed(
            "Rule saved. Its current status is shown below.",
        )),
        (Page::Rules, "result=paused") => Some(Notice::Confirmed(
            "Rule paused. It stays saved and will ignore new events until you resume it.",
        )),
        (Page::Rules, "result=resumed") => Some(Notice::Confirmed(
            "Rule resumed. It will run on the next matching event.",
        )),
        (Page::Rules, "result=removed") => Some(Notice::Confirmed(
            "Rule removed. It will no longer respond to events.",
        )),
        (Page::Rules, "result=draft-changed") => Some(Notice::Warning(
            "The devices, channels or rule changed. Nothing was saved. Check the current choices and try again.",
        )),
        (Page::Rules, "result=conflict") => Some(Notice::Warning(
            "Could not confirm this change. Check the current rules for a duplicate or recent edit, then verify the devices before retrying.",
        )),
        (Page::Rules, "result=busy") => Some(Notice::Warning(
            "The gateway is busy. Your rule change was not saved. Try again when the current operation finishes.",
        )),
        (Page::Pair | Page::Device(_), "result=busy") => Some(Notice::Warning(
            "The gateway is busy. Wait for the current operation to finish and try again.",
        )),
        _ => return Err("404 Not Found"),
    };
    Ok(Request::Page {
        section,
        notice,
        refresh_paused,
    })
}
#[cfg(test)]
pub(super) use tests::access_tests::post_tool;
#[cfg(test)]
mod tests {
    pub(super) mod access_tests;
    mod settings_tests;
    use super::*;
    use futures_lite::{
        future::{block_on, poll_once},
        io::Cursor,
    };

    const TOKEN: &str = "123456789abcdef0123456789abcdef0";
    const FORM: &str = "csrf=123456789abcdef0123456789abcdef0&node=4&endpoint=1&state=on";

    fn post(body: &str) -> String {
        format!(
            "POST /power HTTP/1.1\r\nHost: localhost:5580\r\nOrigin: http://localhost:5580\r\n\
             Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    }

    fn get(path: &str) -> Cursor<String> {
        Cursor::new(format!(
            "GET {path} HTTP/1.1\r\nHost: localhost:5580\r\n\r\n"
        ))
    }

    #[test]
    fn early_form_rejection_delivers_the_response_before_closing() -> Result<()> {
        block_on(async {
            let listener = Async::<TcpListener>::bind(([127, 0, 0, 1], 0))?;
            let address = listener.get_ref().local_addr()?;
            let request = post(FORM);
            let header = request.len() - FORM.len();
            let expected = response(FORBIDDEN, "", "");
            // Model a page that rejects a form from its headers alone. Hold
            // the body in the socket regardless of how TCP groups the writes.
            let server = serve_pages(&listener, async |stream| {
                let mut bytes = vec![0; header];
                stream.read_exact(&mut bytes).await.unwrap();
                expected.clone()
            });
            let client = async {
                let mut socket = Async::<TcpStream>::connect(address).await?;
                socket.write_all(request.as_bytes()).await?;
                let mut reply = String::new();
                socket.read_to_string(&mut reply).await?;
                assert_eq!(reply, expected);
                Ok(())
            };
            deadline(IO_LIMIT, or(server, client))
                .await
                .context("No end of response")?
        })
    }

    fn parse(data: &str) -> Parsed<Request> {
        block_on(read_request(&mut Cursor::new(data.as_bytes()), TOKEN))
    }

    fn snapshot() -> Snapshot {
        let card = dashboard::Card {
            node: 4,
            name: "Plug".into(),
            online: true,
            outlets: vec![(1, Some(false))],
            readings: vec![],
            ..Default::default()
        };
        Snapshot {
            cards: vec![card],
            ..Default::default()
        }
    }

    #[test]
    fn direct_access_checks_peer_numeric_host_and_origin_before_processing_credentials() {
        use crate::listen::Mode;
        let network = Ipv4Addr::new(192, 0, 2, 40);
        let scope = Scope::live(network, Mode::All);
        assert_eq!(scope, Scope::Dashboard);
        assert_eq!(Scope::live(network, Mode::Local), Scope::Denied);
        for mode in [Mode::All, Mode::Local] {
            assert_eq!(Scope::live(Ipv4Addr::new(10, 0, 2, 2), mode), Scope::Local);
        }
        let parse = |input: &str, kind| {
            block_on(read_themed(
                &mut Cursor::new(input),
                &access::Gate::fixture(),
                TOKEN,
                &mut Theme::default(),
                kind,
            ))
        };
        let good = post(FORM).replace("localhost", "192.0.2.3");
        assert!(matches!(
            parse(&good, scope),
            Ok(Incoming::Ui(Request::Power(4, 1, true), _))
        ));
        assert!(matches!(parse(&good, Scope::Denied), Err(FORBIDDEN)));
        for host in [
            "localhost",
            "127.0.0.1",
            "0.0.0.0",
            "gateway.example",
            "224.0.0.1",
            "192.0.2.3:80",
        ] {
            assert!(matches!(
                parse(&good.replace("192.0.2.3", host), scope),
                Err(FORBIDDEN)
            ));
        }
        for invalid in [
            good.replace("Origin: http://192.0.2.3", "Origin: http://192.0.2.4"),
            good.replace("Origin: http://192.0.2.3:5580\r\n", ""),
            good.replace(":5580", ":8081"),
        ] {
            assert!(matches!(parse(&invalid, scope), Err(FORBIDDEN)));
        }
        for (port, suffix) in [(80, ""), (8050, ":8050")] {
            let form = good.replace(":5580", suffix);
            assert!(matches!(
                parse(&form, Scope::Custom(port)),
                Ok(Incoming::Ui(Request::Power(4, 1, true), _))
            ));
            assert!(matches!(parse(&good, Scope::Custom(port)), Err(FORBIDDEN)));
            let mcp = format!("GET /mcp HTTP/1.1\r\nHost: localhost{suffix}\r\n\r\n");
            assert!(matches!(parse(&mcp, Scope::Custom(port)), Err(FORBIDDEN)));
        }
        for path in ["/agent", "/agent/claim", "/mcp"] {
            for host in ["192.0.2.3", "localhost"] {
                let req = format!(
                    "GET {path} HTTP/1.1\r\nHost: {host}:5580\r\nX-Forwarded-For: 127.0.0.1\r\n\r\n"
                );
                assert!(matches!(parse(&req, scope), Err(FORBIDDEN)));
            }
        }
    }

    #[test]
    fn accepts_both_local_hosts_and_split_request_frames() {
        let data = post(FORM);
        let expected = Ok(Request::Power(4, 1, true));
        assert_eq!(parse(&data.replace("localhost", "127.0.0.1")), expected);
        for split in 0..data.len() {
            let first = Cursor::new(&data.as_bytes()[..split]);
            let second = Cursor::new(&data.as_bytes()[split..]);
            assert_eq!(
                block_on(read_request(&mut first.chain(second), TOKEN)),
                expected
            );
        }
    }

    #[test]
    fn requires_origin_host_and_matching_form_on_bounded_request() {
        let good = post(FORM);
        for input in [
            good.replace("Host: localhost", "Host: 10.0.2.100"),
            good.replace("Origin: http://localhost", "Origin: http://127.0.0.1"),
            good.replace("Origin: http://localhost:5580\r\n", ""),
            good.replace("Origin:", "Sec-Fetch-Site: cross-site\r\nOrigin:"),
            good.replace("Host:", "Host: localhost:5580\r\nhost:"),
            good.replace(
                "Content-Type:",
                "Transfer-Encoding: chunked\r\nContent-Type:",
            ),
            good.replace("Content-Length:", "Content-Length: 0\r\nContent-Length:"),
            good.replace("application/x-www-form-urlencoded", "text/plain"),
            good.replace(TOKEN, "00000000000000000000000000000000"),
            good.replace("/power", "/power?state=on"),
            post(&format!("{FORM}&state=off")),
            post(&FORM.replace("endpoint=1", "endpoint=65535")),
            post(&FORM.replace("node=4", "node=18446744073709551615")),
            post(&FORM.replace("state=on", "state=toggle")),
            good[..good.len() - 1].to_owned(),
            post(&"x".repeat(MAX_FORM + 1)),
            "G".repeat(MAX_HEAD + 1),
        ] {
            assert!(parse(&input).is_err());
        }
    }

    #[test]
    fn refresh_modes_accept_only_the_exact_query_on_supported_get_routes() {
        for (path, section, refresh_paused) in [
            ("/mesh", Page::Mesh, false),
            ("/mesh?refresh=live", Page::LiveMesh, false),
            ("/mesh?refresh=paused", Page::Mesh, true),
            ("/events?filter=choose", Page::EventFilters(None), false),
            (
                "/events/4?filter=choose&refresh=paused",
                Page::EventFilters(Some(4)),
                true,
            ),
        ] {
            assert_eq!(
                block_on(read_request(&mut get(path), TOKEN)),
                Ok(Request::Page {
                    section,
                    notice: None,
                    refresh_paused,
                }),
                "{path}"
            );
        }
        for path in [
            "/?refresh=off",
            "/?refresh=paused&result=updated",
            "/?result=updated&refresh=paused",
            "/events?refresh=paused&refresh=paused",
            "/events?filter=choose&refresh=live",
            "/events/4?filter=choose&filter=choose",
            "/events?filter=other",
            "/mesh?filter=choose",
            "/events/4?refresh=paused?",
            "/events/4/5?refresh=paused",
            "/events/?refresh=paused",
            "/events/18446744073709551616?refresh=paused",
            "/device/4?refresh=paused",
            "/mesh?refresh=on",
            "/mesh?refresh=live&refresh=paused",
            "/mesh?refresh=paused&refresh=live",
            "/mesh?refresh=live&result=updated",
            "/mesh/?refresh=live",
            "/?refresh=live",
            "/events?refresh=live",
            "/events/4?refresh=live",
            "/pair?refresh=paused",
            "/pair/status?refresh=paused",
            "/rules?refresh=paused",
            "/settings?refresh=paused",
        ] {
            assert_eq!(
                block_on(read_request(&mut get(path), TOKEN)),
                Err("404 Not Found"),
                "{path}"
            );
        }
        for path in ["/", "/events", "/events/4", "/power", "/mesh"] {
            for mode in ["paused", "live"] {
                let request = post(FORM).replace("/power", &format!("{path}?refresh={mode}"));
                assert_eq!(parse(&request), Err(BAD), "{path}?refresh={mode}");
            }
        }
    }

    #[test]
    fn paused_pages_omit_refresh_for_one_request_and_still_require_a_known_device() {
        block_on(async {
            let server = Server {
                manage: async |_| unreachable!(),
                view: snapshot,
                power: async |_, _, _| unreachable!(),
                gate: access::Gate::fixture(),
                token: TOKEN.into(),
                mesh: Default::default(),
                reading: Cell::default(),
                uploading: Cell::default(),
                busy: Cell::default(),
            };
            for (path, expected) in [
                ("/", "Refresh: 12; url=/"),
                ("/events", "Refresh: 3; url=/events"),
                ("/events/4", "Refresh: 3; url=/events/4"),
            ] {
                let paused = server
                    .handle(&mut get(&format!("{path}?refresh=paused")))
                    .await;
                let (headers, _) = paused.split_once("\r\n\r\n").unwrap();
                assert!(headers.starts_with("HTTP/1.1 200 OK"), "{path}");
                assert!(!headers.contains("Refresh:"), "{path}");
                let live = server.handle(&mut get(path)).await;
                let (headers, _) = live.split_once("\r\n\r\n").unwrap();
                assert!(headers.lines().any(|line| line == expected), "{path}");
            }
            for path in ["/events", "/events/4"] {
                for (mode, query) in [("", ""), ("&refresh=paused", "?refresh=paused")] {
                    let picker = server
                        .handle(&mut get(&format!("{path}?filter=choose{mode}")))
                        .await;
                    let (headers, body) = picker.split_once("\r\n\r\n").unwrap();
                    assert!(headers.starts_with("HTTP/1.1 200 OK"));
                    assert!(!headers.contains("Refresh:"));
                    assert!(body.contains(&format!("href=\"/events/4{query}\"")));
                    assert!(body.contains(&format!("href=\"{path}{query}\">Back to events")));
                }
            }
            for query in [
                "refresh=paused",
                "filter=choose",
                "filter=choose&refresh=paused",
            ] {
                let unknown = server.handle(&mut get(&format!("/events/8?{query}"))).await;
                assert!(unknown.starts_with("HTTP/1.1 404 Not Found"));
            }
        })
    }

    #[test]
    fn renders_uncached_page_and_redirects_after_one_command() {
        block_on(async {
            let calls = Cell::new(0);
            let server = Server {
                manage: async |_| Outcome::Rejected,
                mesh: MeshCache::default(),
                reading: Cell::new(false),
                uploading: Cell::default(),
                view: snapshot,
                power: async |node, endpoint, on| {
                    assert_eq!((node, endpoint, on), (4u64, 1u16, true));
                    calls.set(calls.get() + 1);
                    Ok(())
                },
                gate: access::Gate::fixture(),
                token: TOKEN.into(),
                busy: Cell::new(false),
            };
            let get = "GET / HTTP/1.1\r\nHost: 127.0.0.1:5580\r\n\r\n";
            let page = server.handle(&mut Cursor::new(get)).await;
            let (headers, body) = page.split_once("\r\n\r\n").unwrap();
            assert!(headers.starts_with("HTTP/1.1 200 OK"));
            assert!(headers.contains("Cache-Control: no-store"));
            assert!(headers.contains("Refresh: 12"));
            assert!(headers.contains("default-src 'none'"));
            assert!(headers.contains(&format!("Content-Length: {}", body.len())));
            let nonce = headers
                .split_once("style-src 'nonce-")
                .unwrap()
                .1
                .split('\'')
                .next()
                .unwrap();
            assert!(body.contains(&format!(r#"<style nonce="{nonce}">"#)));
            assert!(body.contains(TOKEN));
            assert!(!headers.contains(TOKEN));
            let result = server.handle(&mut Cursor::new(post(FORM))).await;
            assert!(result.starts_with("HTTP/1.1 303"));
            assert!(result.contains("Location: /?result=updated\r\n"));
            assert!(!result.contains(TOKEN));
            let rejected = server
                .handle(&mut Cursor::new(post(&FORM.replace("node=4", "node=5"))))
                .await;
            assert!(rejected.starts_with("HTTP/1.1 403"));
            assert_eq!(calls.get(), 1);
        });
    }

    #[test]
    fn preview_and_failed_commands_never_report_success() {
        block_on(async {
            let calls = Cell::new(0);
            for preview in [true, false] {
                let server = Server {
                    manage: async |_| Outcome::Rejected,
                    mesh: MeshCache::default(),
                    reading: Cell::new(false),
                    uploading: Cell::default(),
                    view: || Snapshot {
                        preview,
                        ..snapshot()
                    },
                    power: async |_, _, _| {
                        calls.set(calls.get() + 1);
                        anyhow::bail!("private diagnostic")
                    },
                    gate: access::Gate::fixture(),
                    token: TOKEN.into(),
                    busy: Cell::new(false),
                };
                let result = server.handle(&mut Cursor::new(post(FORM))).await;
                assert!(!result.contains("private diagnostic"));
                if preview {
                    assert!(result.starts_with("HTTP/1.1 403"));
                } else {
                    assert!(result.contains("Location: /?result=unconfirmed\r\n"));
                    assert!(!server.busy.get());
                }
            }
            assert_eq!(calls.get(), 1);
        });
    }

    #[test]
    fn known_outlet_losing_its_report_redirects_without_dispatch() {
        block_on(async {
            for (online, last_reading) in [(false, Some(true)), (false, None), (true, None)] {
                let server = Server {
                    manage: async |_| Outcome::Rejected,
                    mesh: MeshCache::default(),
                    reading: Cell::new(false),
                    uploading: Cell::default(),
                    view: || {
                        let mut snapshot = snapshot();
                        snapshot.cards[0].online = online;
                        snapshot.cards[0].outlets[0].1 = last_reading;
                        snapshot
                    },
                    power: async |_, _, _| {
                        panic!("Unavailable outlet should never receive a command")
                    },
                    gate: access::Gate::fixture(),
                    token: TOKEN.into(),
                    busy: Cell::new(false),
                };
                let result = server.handle(&mut Cursor::new(post(FORM))).await;
                assert!(result.starts_with("HTTP/1.1 303 See Other"));
                assert!(result.contains("Location: /?result=unavailable\r\n"));
                let page = server.handle(&mut get("/?result=unavailable")).await;
                assert!(page.contains("The device is unavailable. No command was sent."));
                assert!(!page.contains("<form"));
                let unknown = post(&FORM.replace("endpoint=1", "endpoint=2"));
                let rejected = server.handle(&mut Cursor::new(unknown)).await;
                assert!(rejected.starts_with("HTTP/1.1 403"));
            }
        });
    }

    #[test]
    fn slow_command_keeps_pages_responsive_and_duplicate_submit_is_not_queued() {
        block_on(async {
            let calls = Cell::new(0);
            let server = Server {
                manage: async |_| Outcome::Rejected,
                mesh: MeshCache::default(),
                reading: Cell::new(false),
                uploading: Cell::default(),
                view: snapshot,
                power: async |_, _, _| {
                    calls.set(calls.get() + 1);
                    yield_now().await;
                    Ok(())
                },
                gate: access::Gate::fixture(),
                token: TOKEN.into(),
                busy: Cell::new(false),
            };
            // Leave the first command suspended. Every other response must
            // finish without needing that future to be polled again.
            let mut body = Cursor::new(post(FORM));
            let mut first = std::pin::pin!(server.handle(&mut body));
            assert!(poll_once(first.as_mut()).await.is_none());
            assert_eq!(calls.get(), 1);
            let page = poll_once(server.handle(&mut get("/"))).await.unwrap();
            assert!(page.starts_with("HTTP/1.1 200 OK"));
            let unknown = post(&FORM.replace("endpoint=1", "endpoint=2"));
            let rejected = server.handle(&mut Cursor::new(unknown)).await;
            assert!(rejected.starts_with("HTTP/1.1 403"));
            let duplicate = poll_once(server.handle(&mut Cursor::new(post(FORM))))
                .await
                .unwrap();
            assert!(duplicate.starts_with("HTTP/1.1 303 See Other"));
            assert!(duplicate.contains("Location: /?result=busy\r\n"));
            let busy = server.handle(&mut get("/?result=busy")).await;
            assert!(busy.contains("This request was not sent."));
            let result = first.await;
            assert!(result.contains("Location: /?result=updated\r\n"));
            assert!(!server.busy.get());
            let confirmed = server.handle(&mut get("/?result=updated")).await;
            assert!(confirmed.contains("Power change confirmed."));
            assert!(confirmed.contains("Refresh: 12; url=/\r\n"));
            assert_eq!(calls.get(), 1);
        });
    }

    #[test]
    fn cancelled_handler_releases_the_power_slot_without_retrying() {
        block_on(async {
            let calls = Cell::new(0);
            let server = Server {
                manage: async |_| Outcome::Rejected,
                mesh: MeshCache::default(),
                reading: Cell::new(false),
                uploading: Cell::default(),
                view: snapshot,
                power: async |_, _, _| {
                    calls.set(calls.get() + 1);
                    std::future::pending().await
                },
                gate: access::Gate::fixture(),
                token: TOKEN.into(),
                busy: Cell::new(false),
            };
            assert!(
                poll_once(server.handle(&mut Cursor::new(post(FORM))))
                    .await
                    .is_none()
            );
            assert!(!server.busy.get());
            assert_eq!(calls.get(), 1);
        });
    }
    fn send(path: &str, fields: &str) -> Cursor<String> {
        Cursor::new(post(&format!("csrf={TOKEN}&{fields}")).replacen("/power", path, 1))
    }

    #[test]
    fn pairing_errors_identify_the_input_and_apply_to_any_vendor() {
        for (query, hint) in [
            ("invalid", "Bluetooth setup and Thread"),
            ("photo", "Matter QR code"),
        ] {
            let Request::Page {
                section: Page::Pair,
                notice: Some(Notice::Warning(message)),
                ..
            } = page(&format!("/pair?result={query}")).unwrap()
            else {
                panic!("Missing pairing feedback");
            };
            assert!(message.contains(hint) && !message.contains("IKEA"));
        }
    }

    #[test]
    fn pairing_is_post_only_and_status_refresh_never_reposts_a_code() {
        use dashboard::PairStatus;
        block_on(async {
            let status = Cell::new(PairStatus::Idle);
            let calls = Cell::new(0);
            let server = Server {
                manage: async |a| {
                    let Action::Pair(code) = a else { panic!() };
                    assert_eq!(code.as_str(), "MT:TEST-ONLY.0");
                    calls.set(calls.get() + 1);
                    status.set(PairStatus::Working(Instant::now()));
                    Outcome::Done
                },
                view: || Snapshot {
                    pairing: status.get(),
                    ..snapshot()
                },
                power: async |_, _, _| unreachable!(),
                gate: access::Gate::fixture(),
                token: TOKEN.into(),
                mesh: Default::default(),
                reading: Cell::default(),
                uploading: Cell::default(),
                busy: Cell::default(),
            };
            let page = server.handle(&mut get("/pair")).await;
            assert!(!page.contains("Refresh:"));
            assert!(page.contains(r#"name="code" type="password" autocomplete="off""#));
            assert!(page.contains(r#"method="post" action="/pair/scan""#));
            assert!(page.contains(r#"method="post" action="/pair""#));
            assert!(!page.contains("<script"));
            let query = server.handle(&mut get("/pair?code=MT:TEST-ONLY.0")).await;
            assert!(query.starts_with("HTTP/1.1 404"));
            let redirect = server
                .handle(&mut send("/pair", "code=MT%3ATEST-ONLY.0"))
                .await;
            assert!(redirect.contains("Location: /pair/status\r\n"));
            assert!(!redirect.contains("TEST-ONLY"));
            for path in ["/pair/status", "/pair", "/pair/status"] {
                let response = server.handle(&mut get(path)).await;
                assert!(response.contains("Refresh: 2; url=/pair/status"));
                assert!(!response.contains("TEST-ONLY") && !response.contains("name=\"code\""));
            }
            status.set(PairStatus::Complete(4));
            let done = server.handle(&mut get("/pair/status")).await;
            assert!(!done.contains("Refresh:"));
            assert!(done.contains("Device paired") && done.contains("/device/4"));
            status.set(PairStatus::Pending(5));
            let pending = server.handle(&mut get("/pair/status")).await;
            assert!(pending.contains("Setup needs attention"));
            assert!(!pending.contains("Device paired"));
            status.set(PairStatus::Failed);
            let failure = server.handle(&mut get("/pair/status")).await;
            assert!(!failure.contains("TEST-ONLY"));
            assert!(failure.contains("Pairing did not finish"));
            assert_eq!(calls.get(), 1);
        })
    }

    #[test]
    fn qr_photo_transmits_one_validated_setup_and_releases_the_upload_slot() {
        use crate::native::qr;
        block_on(async {
            let (expected, jpeg) = qr::sample();
            let submissions = Cell::new(0);
            let preview = Cell::new(false);
            let server = Server {
                manage: async |action| {
                    let Action::Pair(code) = action else { panic!() };
                    assert!(code.as_str() == expected);
                    submissions.set(submissions.get() + 1);
                    Outcome::Done
                },
                view: || Snapshot {
                    preview: preview.get(),
                    ..snapshot()
                },
                power: async |_, _, _| unreachable!(),
                gate: access::Gate::fixture(),
                token: TOKEN.into(),
                mesh: MeshCache::default(),
                reading: Cell::default(),
                uploading: Cell::default(),
                busy: Cell::default(),
            };
            let form = server.handle(&mut get("/pair")).await;
            assert!(form.contains(r#"action="/pair/photo" enctype="multipart/form-data""#));
            let submit = async |csrf: &str, bytes: &[u8]| {
                let mut body = format!("--abc123\r\nContent-Disposition: form-data; name=\"csrf\"\r\n\r\n{csrf}\r\n--abc123\r\nContent-Disposition: form-data; name=\"photo\"; filename=\"label.jpg\"\r\nContent-Type: image/jpeg\r\n\r\n").into_bytes();
                body.extend_from_slice(bytes);
                body.extend_from_slice(b"\r\n--abc123--\r\n");
                let mut req = format!("POST /pair/photo HTTP/1.1\r\nHost: localhost:5580\r\nOrigin: http://localhost:5580\r\nContent-Type: multipart/form-data; boundary=abc123\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
                req.extend_from_slice(&body);
                let mut reader = Cursor::new(req);
                let Request::Upload(upload) = read_request(&mut reader, TOKEN).await.unwrap()
                else {
                    panic!()
                };
                // Decode in-process inside the test harness with no BLE adapter.
                let reply = server.pair_photo(&mut reader, upload, qr::decode).await;
                assert!(!reply.contains("label.jpg") && !reply.contains(&expected));
                reply
            };
            preview.set(true);
            assert!(submit(TOKEN, &jpeg).await.starts_with("HTTP/1.1 403"));
            preview.set(false);
            assert!(submit("expired", &jpeg).await.starts_with("HTTP/1.1 403"));
            server.uploading.set(true);
            assert!(
                submit(TOKEN, &jpeg)
                    .await
                    .contains("Location: /pair?result=busy\r\n")
            );
            assert!(server.uploading.replace(false));
            assert!(
                submit(TOKEN, b"not a label")
                    .await
                    .contains("Location: /pair?result=photo\r\n")
            );
            assert_eq!(submissions.get(), 0);
            assert!(
                submit(TOKEN, &jpeg)
                    .await
                    .contains("Location: /pair/status\r\n")
            );
            assert!(!server.uploading.get());
            assert_eq!(submissions.get(), 1);
        })
    }

    #[test]
    fn support_report_requires_a_paired_device_and_previews_exactly_one_read() {
        block_on(async {
            let preview = Cell::new(false);
            let pending = Cell::new(false);
            let calls = Cell::new(0);
            let server = Server {
                manage: async |action| {
                    assert_eq!(action, Action::Report(4));
                    calls.set(calls.get() + 1);
                    match calls.get() {
                        1 => Outcome::Report(r#"{"vendor_id":4660,"product_id":5,"partial":true,"value":"</code>&#%"}"#.into()),
                        2 => Outcome::Busy,
                        3 => Outcome::Report("Private diagnostic".into()),
                        _ => Outcome::Rejected,
                    }
                },
                view: || Snapshot {
                    preview: preview.get(),
                    cards: vec![dashboard::Card {
                        node: 4,
                        pending: pending.get(),
                        name: "Private model label".into(),
                        // A paired device can lack supported subscriptions.
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                power: async |_, _, _| unreachable!(),
                gate: access::Gate::fixture(),
                token: TOKEN.into(),
                mesh: Default::default(),
                reading: Cell::default(),
                uploading: Cell::default(),
                busy: Cell::default(),
            };
            let post_report = |node, csrf: &str| {
                Cursor::new(
                    post(&format!("csrf={csrf}&node={node}")).replace("/power", "/device/report"),
                )
            };
            let send = async || server.handle(&mut post_report(4, TOKEN)).await;
            let form = r#"action="/device/report""#;
            assert!(server.handle(&mut get("/device/4")).await.contains(form));
            assert!(
                server
                    .handle(&mut get("/device/report"))
                    .await
                    .starts_with("HTTP/1.1 404")
            );
            assert!(
                server
                    .handle(&mut post_report(4, "wrong"))
                    .await
                    .starts_with("HTTP/1.1 403")
            );
            assert!(
                server
                    .handle(&mut post_report(99, TOKEN))
                    .await
                    .starts_with("HTTP/1.1 403")
            );
            for unavailable in [&preview, &pending] {
                unavailable.set(true);
                assert!(!server.handle(&mut get("/device/4")).await.contains(form));
                assert!(send().await.starts_with("HTTP/1.1 403"));
                unavailable.set(false);
            }
            server.reading.set(true);
            let busy = "Location: /device/4?result=busy\r\n";
            assert!(send().await.contains(busy));
            assert!(server.reading.replace(false));
            assert_eq!(calls.get(), 0);

            let reply = send().await;
            let (headers, html) = reply.split_once("\r\n\r\n").unwrap();
            assert!(headers.starts_with("HTTP/1.1 200 OK"));
            assert!(headers.contains("Cache-Control: no-store"));
            assert!(headers.contains("default-src 'none'"));
            assert!(!headers.contains("Refresh:"));
            assert!(html.contains("Partial report"));
            assert!(html.contains("Vendor ID <strong>4660</strong>"));
            assert!(html.contains("product ID <strong>5</strong>"));
            assert!(html.contains("&lt;/code&gt;&amp;#%"));
            assert!(html.contains(r#"download="matterscout-device-report.json""#));
            assert!(html.contains("data:application/json;charset=utf-8,%7B"));
            assert!(html.contains("%3C%2Fcode%3E%26%23%25"));
            assert!(!html.contains("Private model label"));
            assert!(!html.contains(TOKEN) && !html.contains("<form") && !html.contains("<script"));
            assert_eq!(calls.get(), 1);
            assert!(!server.reading.get());
            assert!(send().await.contains(busy));
            for _ in 0..2 {
                let reply = send().await;
                assert!(reply.contains("Location: /device/4?result=reportfailed\r\n"));
                assert!(!reply.contains("Private diagnostic"));
            }
            let retry = server
                .handle(&mut get("/device/4?result=reportfailed"))
                .await;
            assert!(retry.contains("Wake the device") && retry.contains(form));
            assert_eq!(calls.get(), 4);
            assert!(!server.reading.get());
        });
    }

    #[test]
    fn device_metadata_and_read_actions_require_known_nodes_and_live_mode() {
        block_on(async {
            let preview = Cell::new(true);
            let calls = Cell::new(0);
            let server = Server {
                manage: async |a| {
                    calls.set(calls.get() + 1);
                    if let Action::Rename {
                        node, name, room, ..
                    } = a
                    {
                        assert_eq!(
                            (node, name.as_str(), room.as_str()),
                            (4, "Desk & lamp", "Büro")
                        );
                    }
                    Outcome::Done
                },
                view: || Snapshot {
                    preview: preview.get(),
                    ..snapshot()
                },
                power: async |_, _, _| unreachable!(),
                gate: access::Gate::fixture(),
                token: TOKEN.into(),
                mesh: Default::default(),
                reading: Cell::default(),
                uploading: Cell::default(),
                busy: Cell::default(),
            };
            for path in ["/device/4", "/pair", "/rules"] {
                let page = server.handle(&mut get(path)).await;
                assert!(!page.contains("Refresh:") && !page.contains("<form"));
            }
            let actions = [
                (
                    "/device",
                    "node=4&name=Desk+%26+lamp&room=B%C3%BCro",
                    "saved",
                ),
                ("/read", "node=4", "read"),
                ("/refresh", "node=4", "refreshed"),
            ];
            for (path, body, _) in actions {
                assert!(
                    server
                        .handle(&mut send(path, body))
                        .await
                        .starts_with("HTTP/1.1 403")
                );
            }
            assert_eq!(calls.get(), 0);
            preview.set(false);
            assert!(
                server
                    .handle(&mut get("/device/8"))
                    .await
                    .starts_with("HTTP/1.1 404")
            );
            for (path, body, result) in actions {
                let response = server
                    .handle(&mut send(path, &body.replace("node=4", "node=8")))
                    .await;
                assert!(response.starts_with("HTTP/1.1 403"));
                let result_path = format!("/device/4?result={result}");
                let answer = server.handle(&mut send(path, body)).await;
                assert!(answer.contains(&format!("Location: {result_path}\r\n")));
                let page = server.handle(&mut get(&result_path)).await;
                assert!(!page.contains("Refresh:"));
                assert!(page.contains("role=\"status\""));
            }
            assert_eq!(calls.get(), 3);
        })
    }

    const JSON: &str = "/rules/json";
    const NEW: &str = "id=&version=";
    const BUTTON: &str = r#"{
  "name": "Desk & TV+",
  "when": {"button":"7-1","presses":2},
  "then": {"power":"4-1","state":"on"}
}"#;
    const MOTION: &str = r#"{"when":{"motion":"5-2"},"then":{"power":"4-1","state":"follow_motion","off_delay_secs":90}}"#;

    fn rule_body(key: &str, text: &str, check: bool) -> String {
        use std::fmt::Write;
        let mut body = format!("{key}&rule=");
        for b in text.bytes() {
            match b {
                b' ' => body.push('+'),
                b'-' | b'.' | b'_' | b'*' | b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z' => {
                    body.push(char::from(b));
                }
                _ => write!(body, "%{b:02X}").unwrap(),
            }
        }
        if check {
            body.push_str("&check=true");
        }
        body
    }

    fn rule_fields(page: &str, r: &crate::rules::Record) -> String {
        assert!(page.contains(&format!(r#"name="id" value="{}""#, r.id)));
        assert!(page.contains(&format!(r#"name="version" value="{}""#, r.version)));
        format!("id={}&version={}", r.id, r.version)
    }

    fn assert_editor(page: &str, text: &str) {
        let escaped = text
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;");
        assert!(page.contains(&format!("{escaped}</textarea>")));
        assert!(page.contains(r#"action="/rules/json""#));
        assert!(page.contains(r#"name="check" value="true""#));
        assert!(page.contains("Check syntax"));
        assert!(!page.contains("Refresh:") && !page.contains("onchange="));
    }

    #[test]
    fn invalid_rule_json_returns_the_draft_without_dispatching_any_action() {
        block_on(async {
            let server = Server {
                manage: async |_| unreachable!(),
                view: snapshot,
                power: async |_, _, _| unreachable!(),
                gate: access::Gate::fixture(),
                token: TOKEN.into(),
                mesh: Default::default(),
                reading: Cell::default(),
                uploading: Cell::default(),
                busy: Cell::default(),
            };
            for text in [
                r#"{"when":</textarea><script>"#.to_owned(),
                "{}".to_owned(),
                BUTTON.replace("Desk & TV+", &"é".repeat(81)),
                BUTTON.replace("7-1", "7-0"),
                BUTTON.replace("7-1", "0-1"),
                BUTTON.replace("4-1", "4-65535"),
                BUTTON.replace("presses\":2", "presses\":3"),
                BUTTON.replace("\"on\"", "\"toggle\""),
                MOTION.replace("90", "86401"),
                MOTION.replace("90", "-1"),
                MOTION.replace("90", "3.5"),
                MOTION.replace("90", "4294967296"),
                MOTION.replace("90", "90,\"off_delay_secs\":120"),
            ] {
                for check in [false, true] {
                    let body = rule_body(NEW, &text, check);
                    let reply = server.handle(&mut send(JSON, &body)).await;
                    assert!(reply.starts_with("HTTP/1.1 422"));
                    assert_editor(&reply, &text);
                    if text.contains("<script>") {
                        assert!(reply.contains("JSON syntax") && reply.contains("column"));
                        assert!(!reply.contains("<script>"));
                    }
                }
            }
        });
    }

    #[test]
    fn a_missing_or_stale_catalog_cannot_be_repaired_by_resubmitting_the_form() {
        use crate::native::{authoring::Directory, reports::Path};
        block_on(async {
            let mut data = snapshot();
            data.cards[0].paths = vec![Path::Power(1)];
            data.cards.push(dashboard::Card {
                node: 8,
                name: "Door".into(),
                paths: vec![Path::Boolean(1)],
                contacts: vec![1],
                ..Default::default()
            });
            let old = Directory::new(&data.cards).version().to_string();
            data.cards[0].node = 14;
            let new = Directory::new(&data.cards).version().to_string();
            assert_ne!(old, new);
            let view = || {
                let mut current = snapshot();
                current.cards = data.cards.clone();
                current
            };
            let server = Server {
                manage: async |_| unreachable!(),
                view,
                power: async |_, _, _| unreachable!(),
                gate: access::Gate::fixture(),
                token: TOKEN.into(),
                mesh: Default::default(),
                reading: Cell::default(),
                uploading: Cell::default(),
                busy: Cell::default(),
            };
            let text = r#"{"when":{"device":"Door","event":"opened"},"then":{"turn_on":"Plug"}}"#;
            for version in [None, Some(old.as_str())] {
                let form = version.map_or_else(|| NEW.to_owned(), |v| format!("{NEW}&catalog={v}"));
                for check in [true, false] {
                    let reply = server
                        .handle(&mut send(JSON, &rule_body(&form, text, check)))
                        .await;
                    assert!(reply.starts_with("HTTP/1.1 422"));
                    assert_editor(&reply, text);
                    assert!(!reply.contains(&format!(r#"name="catalog" value="{new}""#)));
                    if version.is_some() {
                        assert!(reply.contains(&format!(r#"name="catalog" value="{old}""#)));
                    } else {
                        assert!(!reply.contains(r#"name="catalog""#));
                    }
                }
            }
        });
    }

    #[test]
    fn a_maximum_unicode_rule_can_be_checked_without_raising_other_form_limits() {
        use crate::native::{authoring::Directory, reports::Path};
        block_on(async {
            let view = || {
                let mut data = snapshot();
                data.cards[0].label.name = "💡".repeat(64);
                data.cards[0].paths = vec![Path::Power(1)];
                let mut remote = dashboard::Card {
                    node: 7,
                    paths: vec![Path::Button(1)],
                    ..Default::default()
                };
                remote.label.name = "🌃".repeat(64);
                remote.label.buttons.insert(1, "🌓".repeat(32));
                data.cards.push(remote);
                data
            };
            let directory = Directory::new(&view().cards);
            let server = Server {
                manage: async |action| {
                    assert!(matches!(action, Action::Validate(_)));
                    Outcome::Done
                },
                view,
                power: async |_, _, _| unreachable!(),
                gate: access::Gate::fixture(),
                token: TOKEN.into(),
                mesh: Default::default(),
                reading: Cell::default(),
                uploading: Cell::default(),
                busy: Cell::default(),
            };
            let text = serde_json::json!({"name":"🏡".repeat(80),
                "when":directory.events(7)[0]["when"],
                "then":{"turn_on":"💡".repeat(64),"notify":["script"],"message":"🏡".repeat(240)}
            })
            .to_string();
            let body = rule_body(
                &format!("{NEW}&catalog={}", directory.version()),
                &text,
                true,
            );
            assert!(body.len() > MAX_FORM);
            let reply = server.handle(&mut send(JSON, &body)).await;
            assert!(reply.starts_with("HTTP/1.1 200"));
            assert!(reply.contains("Syntax valid") && reply.contains("Press 🌓"));
            assert_editor(&reply, &text);
            assert!(
                server
                    .handle(&mut send(JSON, &"x".repeat(MAX_RULE_FORM + 1)))
                    .await
                    .starts_with("HTTP/1.1 400")
            );
        });
    }

    #[test]
    fn browser_rule_edits_persist_and_stale_forms_cannot_erase_changes() {
        use crate::{
            native::{authoring::Directory, reports::Path},
            rules::{self, Origin, Rule},
        };
        block_on(async {
            // The real parser, renderer and storage transaction run against
            // a temporary inventory. No requests reach a device.
            let tmp = tempfile::tempdir().unwrap();
            let saved = || rules::records(tmp.path()).unwrap();
            let preview = Cell::new(false);
            let busy = Cell::new(false);
            let checks = Cell::new(0);
            let server = Server {
                manage: async |action| {
                    let (change, dry_run) = match action {
                        Action::Edit(change) => (change, false),
                        Action::Validate(change) => {
                            checks.set(checks.get() + 1);
                            (change, true)
                        }
                        _ => unreachable!(),
                    };
                    if busy.get() {
                        return Outcome::Busy;
                    }
                    let validate = |record: &crate::rules::Record| {
                        if matches!(record.rule, Rule::Button(b) if b.target.node != 4) {
                            anyhow::bail!("Check the <plug> & endpoint.");
                        }
                        Ok(())
                    };
                    match rules::change_at(tmp.path(), change, Origin::Dashboard, dry_run, validate)
                    {
                        Ok(_) => Outcome::Done,
                        Err(err) => Outcome::RuleIssue(err.to_string()),
                    }
                },
                view: || {
                    let mut view = snapshot();
                    view.cards[0].paths = vec![Path::Power(1)];
                    for (node, path) in [(5, Path::Motion(2)), (7, Path::Button(1))] {
                        view.cards.push(dashboard::Card {
                            node,
                            paths: vec![path],
                            ..Default::default()
                        });
                    }
                    view.preview = preview.get();
                    view.rules = saved();
                    view
                },
                power: async |_, _, _| unreachable!(),
                gate: access::Gate::fixture(),
                token: TOKEN.into(),
                mesh: Default::default(),
                reading: Cell::default(),
                uploading: Cell::default(),
                busy: Cell::default(),
            };
            let submit = async |route: &str, body: &str, result: &str| {
                let reply = server.handle(&mut send(route, body)).await;
                let location = format!("/rules?result={result}");
                assert!(reply.starts_with("HTTP/1.1 303"));
                assert!(reply.contains(&format!("Location: {location}\r\n")));
                let page = server.handle(&mut get(&location)).await;
                assert!(page.contains("role=\"status\""));
                assert!(!page.contains("Refresh:"));
                page
            };
            let feedback =
                async |key: &str, text: &str, check: bool, status: u16, message: &str| {
                    let body = rule_body(key, text, check);
                    let reply = server.handle(&mut send(JSON, &body)).await;
                    assert!(reply.starts_with(&format!("HTTP/1.1 {status} ")));
                    assert!(reply.contains(message));
                    assert_editor(&reply, text);
                    reply
                };
            let enable = "/rules/enable";
            let remove = "/rules/remove";
            let checked = feedback(NEW, BUTTON, true, 200, "Nothing has been saved").await;
            assert!(checked.contains(r#"name="id" value="""#));
            assert!(checked.contains(r#"name="version" value="""#));
            assert_eq!(checks.get(), 1);
            let longest = BUTTON.replace("Desk & TV+", &"é".repeat(80));
            feedback(NEW, &longest, true, 200, "Syntax valid").await;
            let control = BUTTON.replace("Desk & TV+", r"Desk\nTV");
            feedback(NEW, &control, true, 422, "control").await;
            feedback(
                NEW,
                &MOTION.replace("90", "86400"),
                true,
                200,
                "Syntax valid",
            )
            .await;
            for check in [false, true] {
                let unknown = BUTTON.replace("4-1", "8-1");
                let retry =
                    feedback(NEW, &unknown, check, 422, "&lt;plug&gt; &amp; endpoint").await;
                assert!(!retry.contains("<plug>"));
            }
            assert!(tmp.path().read_dir().unwrap().next().is_none());

            let directory = Directory::new(&(server.view)().cards);
            let pretty_rule = |record: &crate::rules::Record| directory.pretty(record);
            let page = submit(JSON, &rule_body(NEW, BUTTON, false), "saved").await;
            assert!(page.contains("Rule saved.") && page.contains("Desk &amp; TV+"));
            let original = saved().remove(0);
            assert_editor(&page, &pretty_rule(&original));
            assert_eq!(original.origin, Origin::Dashboard);
            assert!(matches!(original.rule, Rule::Button(b) if b.presses == 2 && b.on));
            let first = rule_fields(&page, &original);
            feedback(NEW, BUTTON, true, 422, "Duplicate").await;
            feedback(NEW, BUTTON, false, 422, "Duplicate").await;

            let pause = format!("{first}&enabled=false");
            busy.set(true);
            assert!(
                submit(enable, &pause, "busy")
                    .await
                    .contains("gateway is busy")
            );
            feedback(&first, BUTTON, false, 422, "gateway is busy").await;
            assert_eq!(saved(), std::slice::from_ref(&original));
            busy.set(false);
            let page = submit(enable, &pause, "paused").await;
            assert!(page.contains("Rule paused."));
            let paused = saved().remove(0);
            assert!(!paused.enabled);
            assert_eq!(paused.id, original.id);
            assert_ne!(paused.version, original.version);
            let second = rule_fields(&page, &paused);
            // An old open tab cannot validate, update, remove or resume this rule.
            let update = BUTTON
                .replace("Desk & TV+", "Desk off")
                .replace("presses\":2", "presses\":1")
                .replace("\"on\"", "\"off\"");
            let before = checks.get();
            for check in [false, true] {
                let retry = feedback(&first, &update, check, 422, "reopen the latest rule").await;
                assert_eq!(rule_fields(&retry, &original), first);
            }
            assert_eq!(checks.get(), before);
            submit(remove, &first, "conflict").await;
            submit(enable, &format!("{first}&enabled=true"), "conflict").await;

            let checked = feedback(&second, &update, true, 200, "Syntax valid").await;
            assert_eq!(rule_fields(&checked, &paused), second);
            assert_eq!(saved(), [paused]);
            let page = submit(JSON, &rule_body(&second, &update, false), "saved").await;
            let edited = saved().remove(0);
            assert_eq!(edited.name, "Desk off");
            assert!(matches!(edited.rule, Rule::Button(b) if b.presses == 1 && !b.on));
            assert!(!edited.enabled);
            assert_editor(&page, &pretty_rule(&edited));
            let third = rule_fields(&page, &edited);
            submit(remove, &second, "conflict").await;

            let page = submit(enable, &format!("{third}&enabled=true"), "resumed").await;
            assert!(page.contains("Rule resumed."));
            let resumed = saved().remove(0);
            assert!(resumed.enabled);
            let off = rule_fields(&page, &resumed);
            assert_ne!(off, first);
            submit(enable, &pause, "conflict").await;

            let sensor = || {
                saved()
                    .into_iter()
                    .find(|r| matches!(r.rule, Rule::Motion { .. }))
                    .unwrap()
            };
            let page = submit(JSON, &rule_body(NEW, MOTION, false), "saved").await;
            let before = rule_fields(&page, &sensor());
            assert_editor(&page, &pretty_rule(&sensor()));
            let edit = MOTION.replace("90", "120");
            let page = submit(JSON, &rule_body(&before, &edit, false), "saved").await;
            let after = rule_fields(&page, &sensor());
            assert!(matches!(
                sensor().rule,
                Rule::Motion {
                    off_delay_secs: 120,
                    ..
                }
            ));
            assert_editor(&page, &pretty_rule(&sensor()));
            assert_ne!(before, after);
            submit(remove, &before, "conflict").await;
            let invalid = MOTION.replace("90", "86401");
            feedback(&after, &invalid, true, 422, "86400").await;
            let records = saved();
            assert_eq!(records.len(), 2);

            preview.set(true);
            let page = server.handle(&mut get("/rules")).await;
            assert!(!page.contains("<form"));
            for (path, body) in [
                (remove, after.clone()),
                (JSON, rule_body(NEW, BUTTON, false)),
                (JSON, rule_body(&after, MOTION, true)),
                (JSON, rule_body(&after, MOTION, false)),
            ] {
                let denied = server.handle(&mut send(path, &body)).await;
                assert!(denied.starts_with("HTTP/1.1 403"));
            }
            assert_eq!(saved(), records);
            preview.set(false);
            assert!(
                submit(remove, &after, "removed")
                    .await
                    .contains("Rule removed.")
            );
            submit(remove, &off, "removed").await;
            assert!(saved().is_empty());
        })
    }

    #[test]
    fn live_mesh_shares_surveys_and_pausing_only_reads_the_cache() {
        const LIVE: &str = "/mesh?refresh=live";
        const PAUSED: &str = "/mesh?refresh=paused";
        const SETTLED: &str = "Refresh: 60; url=/mesh?refresh=live";
        block_on(async {
            let server = Server {
                manage: async |_| unreachable!(),
                view: snapshot,
                power: async |_, _, _| unreachable!(),
                gate: access::Gate::fixture(),
                token: TOKEN.into(),
                mesh: MeshCache::default(),
                reading: Cell::default(),
                uploading: Cell::default(),
                busy: Cell::default(),
            };
            let calls = Cell::new(0);
            let (release, gate) = async_channel::bounded(1);
            let capture = async |nodes: Vec<u64>, preview: &dyn Fn(&mesh::Mesh)| {
                assert_eq!(nodes, [4]);
                calls.set(calls.get() + 1);
                if calls.get() > 1 {
                    anyhow::bail!("simulated survey failure");
                }
                let map = mesh::Mesh::default();
                preview(&map);
                gate.recv().await?;
                Ok(map)
            };
            let check = async |path: &str, expected: Option<&str>| {
                let reply = server.handle(&mut get(path)).await;
                let (headers, _) = reply.split_once("\r\n\r\n").unwrap();
                assert!(headers.starts_with("HTTP/1.1 200 OK"), "{path}");
                let mut refresh = headers.lines().filter(|line| line.starts_with("Refresh:"));
                assert_eq!(refresh.next(), expected, "{path}");
                assert_eq!(refresh.next(), None, "{path}");
            };
            let exercise = async {
                check(PAUSED, None).await;
                assert!(server.mesh.jobs.is_empty());
                assert_eq!(calls.get(), 0);

                check(LIVE, Some("Refresh: 3; url=/mesh?refresh=live")).await;
                check(PAUSED, None).await;
                assert!(server.mesh.data.borrow().loading);
                check("/mesh", Some("Refresh: 3; url=/mesh")).await;
                assert!(server.mesh.jobs.is_empty());
                release.try_send(())?;
                while server.mesh.data.borrow().loading {
                    yield_now().await;
                }
                check(LIVE, Some(SETTLED)).await;
                check("/mesh", None).await;
                check(PAUSED, None).await;
                assert_eq!(calls.get(), 1);

                // A stale map stays available while paused. A new live request
                // tries once and keeps the normal live interval even on failure.
                server.mesh.attempt.set(None);
                check(PAUSED, None).await;
                assert_eq!(calls.get(), 1);
                check(LIVE, Some(SETTLED)).await;
                assert!(server.mesh.data.borrow().failed);
                check(LIVE, Some(SETTLED)).await;
                check("/mesh", None).await;
                check(PAUSED, None).await;
                assert_eq!(calls.get(), 2);
                Ok(())
            };
            deadline(
                Duration::from_secs(2),
                or(server.mesh.process(capture), exercise),
            )
            .await
            .unwrap()
            .unwrap();
        });
    }

    #[test]
    fn mesh_survey_outlives_the_request_and_duplicate_refreshes_share_the_result() {
        block_on(async {
            let cache = MeshCache::default();
            let calls = Cell::new(0);
            let capture = async |_: Vec<u64>, _: &dyn Fn(&mesh::Mesh)| {
                calls.set(calls.get() + 1);
                yield_now().await;
                Ok(mesh::Mesh::default())
            };
            // A browser can leave the page after its survey is requested.
            assert!(poll_once(cache.update(vec![4])).await.is_none());
            assert!(cache.data.borrow().loading);
            assert!(poll_once(cache.update(vec![4])).await.is_some());
            assert_eq!(cache.jobs.len(), 1);
            let exercise = async {
                while cache.data.borrow().loading {
                    yield_now().await;
                }
                assert!(cache.data.borrow().mesh.is_some());
                cache.update(vec![4]).await;
                assert_eq!(calls.get(), 1);
                cache.update(vec![4, 5]).await;
                assert_eq!(calls.get(), 2);
                Ok(())
            };
            deadline(Duration::from_secs(2), or(cache.process(capture), exercise))
                .await
                .unwrap()
                .unwrap();
        });
    }

    #[test]
    fn mesh_shows_a_preview_then_keeps_the_last_result_until_the_next_survey_finishes() {
        block_on(async {
            let cache = MeshCache::default();
            let (release, gate) = async_channel::bounded(1);
            let capture = async |nodes: Vec<u64>, preview: &dyn Fn(&mesh::Mesh)| {
                preview(&mesh::Mesh {
                    unmapped: nodes,
                    ..Default::default()
                });
                gate.recv().await?;
                Ok(mesh::Mesh::default())
            };
            let exercise = async {
                for (nodes, expected) in [
                    (vec![5], vec![5]),
                    (vec![5], vec![]),
                    (vec![5, 6], vec![5, 6]),
                ] {
                    // Simulate cache expiry. Never wait on a real sensor here.
                    cache.attempt.set(None);
                    cache.update(nodes.clone()).await;
                    cache.update(nodes).await;
                    {
                        let data = cache.data.borrow();
                        assert!(data.loading && data.captured.is_some());
                        assert_eq!(data.mesh.as_ref().unwrap().unmapped, expected);
                        assert!(cache.jobs.is_empty());
                    }
                    release.try_send(())?;
                    while cache.data.borrow().loading {
                        yield_now().await;
                    }
                    assert!(
                        cache
                            .data
                            .borrow()
                            .mesh
                            .as_ref()
                            .unwrap()
                            .unmapped
                            .is_empty()
                    );
                }
                Ok(())
            };
            deadline(Duration::from_secs(2), or(cache.process(capture), exercise))
                .await
                .unwrap()
                .unwrap();
        })
    }

    #[test]
    fn cached_mesh_and_events_are_script_free_and_never_return_tokens_in_the_headers() {
        block_on(async {
            let cache = MeshCache::default();
            cache.attempt.set(Some(Instant::now()));
            cache.nodes.replace(vec![4]);
            cache.data.borrow_mut().mesh = Some(mesh::Mesh {
                routers: vec![mesh::Router {
                    local: true,
                    border: true,
                    id: 4,
                    ..Default::default()
                }],
                ..Default::default()
            });
            let server = Server {
                manage: async |_| unreachable!(),
                view: snapshot,
                power: async |_, _, _| unreachable!(),
                gate: access::Gate::fixture(),
                token: TOKEN.into(),
                mesh: cache,
                reading: Cell::default(),
                uploading: Cell::default(),
                busy: Cell::default(),
            };
            for (path, expected) in [
                ("/mesh", "SLZB-07"),
                ("/mesh?refresh=live", "SLZB-07"),
                ("/mesh?refresh=paused", "SLZB-07"),
                ("/events", "Refresh: 3; url=/events"),
                ("/events/4", "Refresh: 3; url=/events/4"),
            ] {
                let page = server.handle(&mut get(path)).await;
                assert!(page.contains(expected));
                assert!(!page.contains("TEST-ONLY") && !page.contains("<script"));
                assert!(!page.split_once("\r\n\r\n").unwrap().0.contains(TOKEN));
            }
        })
    }
}
