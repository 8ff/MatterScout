//! One CLI request per local socket. Only the runner holds a Matter identity.
//! The path stays accessible across the host and Thread network namespaces.
use std::{
    cell::RefCell,
    fmt,
    fs::{self, Metadata, Permissions},
    io::{self, ErrorKind, Write},
    os::unix::{
        fs::{FileTypeExt, MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use async_channel::{Receiver, Sender, bounded};
use async_io::{Async, Timer};
use futures_lite::{
    future::{block_on, or, yield_now},
    io::{AsyncReadExt, AsyncWriteExt},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};

use super::authoring;

const SOCKET: &str = "state/native/controller.sock";
const GREETING: &str = "matter-gw/1";
const MAX_CODE: usize = 1024;
// Named proposals can contain several escaped Unicode display names.
const MAX_REQUEST: usize = 8192;
const MAX_RESPONSE: usize = 512 * 1024;
const IO_LIMIT: Duration = Duration::from_secs(3);
const QUEUE_LIMIT: Duration = Duration::from_secs(5);
const COMMAND_LIMIT: Duration = Duration::from_secs(70);
const PAIR_LIMIT: Duration = Duration::from_secs(320);
const KEEPALIVE: Duration = Duration::from_secs(15);
const EXPIRED: &str = "Native controller busy. Request expired before dispatch.";

type Stream = Async<UnixStream>;
type Reply = Result<Vec<String>, String>;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Request {
    Nodes,
    Read { node: u64 },
    Refresh { node: u64 },
    Power { node: u64, endpoint: u16, on: bool },
    Pair { code: String },
    Author(authoring::Operation),
    Watch,
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Nodes => "Nodes",
            Self::Read { .. } => "Read",
            Self::Refresh { .. } => "Refresh",
            Self::Power { .. } => "Power",
            Self::Pair { .. } => "Pair { code: [redacted] }",
            Self::Author(_) => "Author",
            Self::Watch => "Watch",
        })
    }
}

impl Request {
    fn validate(&self) -> Result<()> {
        if let Self::Pair { code } = self {
            ensure!(
                (1..=MAX_CODE).contains(&code.len()),
                "Expected a Matter setup code of at most {MAX_CODE} bytes"
            );
        }
        Ok(())
    }
}

pub(super) struct Call {
    request: Request,
    queued: Instant,
    admitted: Sender<()>,
    response: Sender<Reply>,
}

impl Call {
    /// Carry the original receipt time into the action queue. Waiting for a
    /// command handler must not give an older request priority over a button.
    pub fn into_parts(self) -> (Request, Instant, Responder) {
        (self.request, self.queued, Responder(self.response))
    }
}

pub(super) struct Responder(Sender<Reply>);

impl Responder {
    /// The client disconnected or timed out. A command that has already
    /// reached a device still needs its normal verification.
    pub async fn closed(&self) {
        self.0.closed().await;
    }

    pub fn reply(self, result: Result<Vec<String>>) {
        let _ = self.0.try_send(result.map_err(|e| e.to_string()));
    }
}

async fn within<T>(limit: Duration, operation: impl Future<Output = Result<T>>) -> Result<T> {
    or(operation, async {
        Timer::after(limit).await;
        bail!("Native controller socket timed out")
    })
    .await
}

// Prefix JSON with its byte length. Check the limit before allocating and
// bound the entire frame, including a peer that dribbles a byte at a time.
async fn read<T: DeserializeOwned>(mut stream: &Stream, max: usize, limit: Duration) -> Result<T> {
    within(limit, async {
        let mut header = [0; 4];
        stream.read_exact(&mut header).await?;
        let len = u32::from_be_bytes(header) as usize;
        ensure!((1..=max).contains(&len), "Invalid native message length");
        let mut data = vec![0; len];
        stream.read_exact(&mut data).await?;
        Ok(serde_json::from_slice(&data)?)
    })
    .await
}

async fn write(mut stream: &Stream, msg: &impl Serialize, max: usize) -> Result<()> {
    // Grow with the message, so a heartbeat or single report doesn't allocate
    // the entire inventory limit. Refuse oversized messages before sending.
    let mut frame = vec![0; 4];
    serde_json::to_writer(&mut frame, msg)?;
    let len = frame.len() - 4;
    ensure!(len <= max, "Native message exceeds {max} bytes");
    frame[..4].copy_from_slice(&(len as u32).to_be_bytes());
    within(IO_LIMIT, async {
        stream.write_all(&frame[..4 + len]).await?;
        Ok(())
    })
    .await
}

fn inspect(path: &Path) -> Result<Option<Metadata>> {
    let native = path.parent().context("Missing native directory")?;
    let state = native.parent().context("Missing gateway directory")?;
    let mut owner = None;
    for entry in [state, native, path] {
        let meta = match entry.symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            other => other?,
        };
        ensure!(
            *owner.get_or_insert(meta.uid()) == meta.uid(),
            "Native socket and directories must have the same owner"
        );
        if entry == path {
            ensure!(meta.file_type().is_socket(), "Expected a native socket");
            return Ok(Some(meta));
        }
        ensure!(
            meta.is_dir() && meta.mode() & 0o777 == 0o700,
            "Expected private gateway directories (0700)"
        );
    }
    unreachable!()
}

async fn connect(path: &Path) -> Result<Option<Stream>> {
    within(IO_LIMIT, async {
        match Stream::connect(path).await {
            Ok(stream) => Ok(Some(stream)),
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
                Ok(None)
            }
            Err(e) => Err(e.into()),
        }
    })
    .await
}

/// Only an absent or refused socket permits the CLI to open the fabric
/// itself. Losing the reply to Power or Pair leaves its outcome unknown.
pub(super) fn forward(request: Request) -> Result<bool> {
    block_on(forward_at(
        Path::new(SOCKET),
        request,
        output(io::stdout(), None),
    ))
}

pub(super) fn forward_watch(node: Option<u64>) -> Result<bool> {
    block_on(forward_at(
        Path::new(SOCKET),
        Request::Watch,
        output(io::stdout(), node),
    ))
}

/// The stdio bridge may only request authoring operations. It must never fall
/// back to opening the controller identity or running a second controller.
pub(super) fn call_tool(name: String, arguments: Map<String, Value>) -> Result<Value> {
    let operation = authoring::parse(&name, arguments)?;
    let mut result = None;
    let connected = block_on(forward_at(
        Path::new(SOCKET),
        Request::Author(operation),
        |line| {
            ensure!(result.is_none(), "Unexpected extra reply from the gateway");
            result = Some(serde_json::from_str(line).context("Invalid gateway response")?);
            Ok(())
        },
    ))?;
    ensure!(
        connected,
        "Gateway unavailable. Start the gateway and run MCP in the same gateway directory."
    );
    result.context("No reply from the gateway. Check list_rules before retrying a write.")
}

fn output(mut writer: impl Write, node: Option<u64>) -> impl FnMut(&str) -> Result<()> {
    let prefix = node.map(|n| format!("node {n}  "));
    move |line| {
        if prefix.as_deref().is_none_or(|p| line.starts_with(p)) {
            writeln!(writer, "{line}")?;
        }
        Ok(())
    }
}

async fn forward_at(
    path: &Path,
    request: Request,
    mut output: impl FnMut(&str) -> Result<()>,
) -> Result<bool> {
    request.validate()?;
    let Some(meta) = inspect(path)? else {
        return Ok(false);
    };
    let Some(stream) = connect(path).await? else {
        return Ok(false);
    };
    // A refused connection after interrupted startup needs no cleanup from
    // the CLI. Never exchange protocol data with a non-private listener.
    ensure!(
        meta.mode() & 0o777 == 0o600,
        "Expected a private native socket (0600)"
    );
    // A successful connect can still be in the kernel accept queue. Don't
    // leave a Power command there to execute much later if the runner is busy.
    ensure!(
        read::<String>(&stream, MAX_REQUEST, IO_LIMIT).await? == GREETING,
        "Unexpected native controller protocol"
    );
    write(&stream, &request, MAX_REQUEST).await?;
    let watch = request == Request::Watch;
    let limit = match request {
        Request::Pair { .. } => PAIR_LIMIT,
        Request::Watch => 2 * KEEPALIVE,
        _ => COMMAND_LIMIT + 2 * IO_LIMIT,
    };
    let lost = match request {
        Request::Pair { .. } => "No pairing reply. Check the node list before retrying.",
        Request::Power { .. } => {
            "Native controller did not reply. Check the device before retrying."
        }
        Request::Watch => "Native watch disconnected. Events may have been missed.",
        Request::Author(_) => "Gateway did not reply. Check list_rules before retrying a write.",
        _ => "Native controller did not reply",
    };
    drop(request);
    let mut initial = true;
    loop {
        let reply: Reply = read(&stream, MAX_RESPONSE, limit).await.context(lost)?;
        let lines = reply.map_err(|message| {
            let text: String = message
                .chars()
                .filter(|c| !c.is_control())
                .take(512)
                .collect();
            anyhow!(text)
        })?;
        if initial && watch {
            eprintln!("Watching native Matter reports…");
            initial = false;
        }
        for line in lines {
            ensure!(!line.chars().any(char::is_control), "Invalid native output");
            output(&line)?;
        }
        if !watch {
            return Ok(true);
        }
    }
}

pub(super) struct Server {
    path: PathBuf,
    inode: (u64, u64),
    listener: Async<UnixListener>,
    calls: Sender<Call>,
    pending: Receiver<Call>,
    watchers: RefCell<Vec<Sender<String>>>,
}

impl Server {
    /// The caller must already hold Store's exclusive directory lock and
    /// keep it until this server is dropped. Only this path removes stale sockets.
    pub fn bind() -> Result<Self> {
        Self::bind_at(Path::new(SOCKET))
    }

    fn bind_at(path: &Path) -> Result<Self> {
        // A crash after bind but before chmod leaves a socket with the
        // process umask. Only the locked server can reclaim such an inode.
        if inspect(path)?.is_some() {
            ensure!(
                block_on(connect(path))?.is_none(),
                "Native runner is already listening"
            );
            fs::remove_file(path)?;
        }
        let listener = Async::<UnixListener>::bind(path)?;
        fs::set_permissions(path, Permissions::from_mode(0o600))?;
        let meta = path.symlink_metadata()?;
        let (calls, pending) = bounded(4);
        Ok(Self {
            path: path.to_owned(),
            inode: (meta.dev(), meta.ino()),
            listener,
            calls,
            pending,
            watchers: RefCell::default(),
        })
    }

    pub async fn next(&self) -> Result<Call> {
        loop {
            let call = self.pending.recv().await?;
            if call.response.is_closed() {
                continue;
            }
            if call.queued.elapsed() >= QUEUE_LIMIT {
                call.into_parts().2.reply(Err(anyhow!(EXPIRED)));
            } else if call.admitted.try_send(()).is_ok() {
                return Ok(call);
            }
        }
    }

    pub fn publish(&self, line: &str) {
        // Drop a lagging subscriber rather than stall the Matter transport
        // or silently skip events in its stream.
        self.watchers
            .borrow_mut()
            .retain(|tx| line.len() <= 4096 && tx.try_send(line.to_owned()).is_ok());
    }

    pub async fn serve(&self) -> Result<()> {
        // Two watches plus two long operations can coexist while two more
        // clients still get a greeting and a bounded queue or busy response.
        let pair = || or(self.worker(), self.worker());
        or(or(pair(), pair()), pair()).await
    }

    async fn worker(&self) -> Result<()> {
        loop {
            let (stream, _) = match self.listener.accept().await {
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
                result => result?,
            };
            // Bad frames, closed clients and timeouts affect only their socket.
            if write(&stream, &GREETING, MAX_REQUEST).await.is_ok()
                && let Ok(request) = read(&stream, MAX_REQUEST, IO_LIMIT).await
            {
                let disconnect = async {
                    let _ = (&stream).read(&mut [0]).await;
                    Ok(())
                };
                let _ = or(disconnect, self.handle(&stream, request)).await;
            }
            yield_now().await;
        }
    }

    fn subscribe(&self) -> Option<Receiver<String>> {
        let mut watchers = self.watchers.borrow_mut();
        watchers.retain(|w| !w.is_closed());
        if watchers.len() >= 2 {
            return None;
        }
        let (tx, rx) = bounded(32);
        watchers.push(tx);
        Some(rx)
    }

    async fn handle(&self, stream: &Stream, request: Request) -> Result<()> {
        if let Err(e) = request.validate() {
            return write(stream, &Reply::Err(e.to_string()), MAX_RESPONSE).await;
        }
        if request == Request::Watch {
            let Some(rx) = self.subscribe() else {
                return write(
                    stream,
                    &Reply::Err("Too many native watches".into()),
                    MAX_RESPONSE,
                )
                .await;
            };
            let mut lines = Vec::new();
            loop {
                write(stream, &Reply::Ok(lines), MAX_RESPONSE).await?;
                lines = or(async { rx.recv().await.map(|line| vec![line]) }, async {
                    Timer::after(KEEPALIVE).await;
                    Ok(Vec::new())
                })
                .await?;
            }
        }
        let reply = self.dispatch(request, Instant::now()).await?;
        write(stream, &reply, MAX_RESPONSE).await
    }

    async fn dispatch(&self, request: Request, queued: Instant) -> Result<Reply> {
        let limit = if matches!(request, Request::Pair { .. }) {
            PAIR_LIMIT
        } else {
            COMMAND_LIMIT
        };
        let (admitted, started) = bounded(1);
        let (response, rx) = bounded(1);
        let call = Call {
            request,
            queued,
            admitted,
            response,
        };
        if self.calls.try_send(call).is_err() {
            return Ok(Reply::Err("Native controller busy".into()));
        }
        // Both dispatchers can be busy pairing or reading a sleeping device.
        // Give the caller a timely answer even if nobody dequeues the call.
        // Dropping both receivers prevents the queued request running later.
        let accepted = or(async { started.recv().await.is_ok() }, async {
            Timer::at(queued + QUEUE_LIMIT).await;
            false
        })
        .await;
        if !accepted {
            return Ok(Reply::Err(EXPIRED.into()));
        }
        within(limit.saturating_sub(queued.elapsed()), async {
            Ok(rx.recv().await?)
        })
        .await
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Ok(Some(meta)) = inspect(&self.path)
            && self.inode == (meta.dev(), meta.ino())
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_lite::future::try_zip;
    use std::os::unix::fs::{DirBuilderExt, symlink};

    fn fixture() -> Result<(tempfile::TempDir, PathBuf)> {
        let dir = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()?;
        let native = dir.path().join("native");
        fs::DirBuilder::new().mode(0o700).create(&native)?;
        Ok((dir, native.join("controller.sock")))
    }

    async fn submit(path: &Path, request: &Request) -> Result<Stream> {
        let socket = Stream::connect(path).await?;
        assert_eq!(
            read::<String>(&socket, MAX_REQUEST, IO_LIMIT).await?,
            GREETING
        );
        write(&socket, request, MAX_REQUEST).await?;
        Ok(socket)
    }

    #[test]
    fn only_missing_and_stale_sockets_allow_direct_access() -> Result<()> {
        let (_dir, path) = fixture()?;
        let forward = || block_on(forward_at(&path, Request::Nodes, |_| Ok(())));
        assert!(!forward()?);
        drop(UnixListener::bind(&path)?);
        fs::set_permissions(&path, Permissions::from_mode(0o600))?;
        assert!(!forward()?);
        assert!(path.exists()); // CLI leaves stale cleanup to the lock holder.
        let server = Server::bind_at(&path)?;
        assert_eq!(inspect(&path)?.unwrap().mode() & 0o777, 0o600);
        assert!(Server::bind_at(&path).is_err());
        drop(server);
        assert!(!path.exists());

        let server = Server::bind_at(&path)?;
        fs::remove_file(&path)?;
        fs::write(&path, "replacement")?;
        drop(server);
        assert!(forward().is_err());
        assert!(Server::bind_at(&path).is_err());
        assert_eq!(fs::read_to_string(&path)?, "replacement");
        fs::remove_file(&path)?;
        symlink("missing", &path)?;
        assert!(forward().is_err());
        assert!(Server::bind_at(&path).is_err());
        fs::remove_file(&path)?;
        fs::set_permissions(path.parent().unwrap(), Permissions::from_mode(0o755))?;
        assert!(forward().is_err());
        assert!(Server::bind_at(&path).is_err());
        Ok(())
    }

    #[test]
    fn restart_can_reclaim_a_socket_left_between_bind_and_chmod() -> Result<()> {
        let (_dir, path) = fixture()?;
        let listener = UnixListener::bind(&path)?;
        fs::set_permissions(&path, Permissions::from_mode(0o755))?;
        // Neither a CLI nor a second server may use the unfinished listener.
        assert!(block_on(forward_at(&path, Request::Nodes, |_| Ok(()))).is_err());
        assert!(Server::bind_at(&path).is_err());
        drop(listener);
        assert!(!block_on(forward_at(&path, Request::Nodes, |_| Ok(())))?);
        assert!(path.exists());
        let server = Server::bind_at(&path)?;
        assert_eq!(inspect(&path)?.unwrap().mode() & 0o777, 0o600);
        drop(server);
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn cli_does_not_send_a_command_to_an_unrecognized_peer() -> Result<()> {
        let (_dir, path) = fixture()?;
        let listener = Async::<UnixListener>::bind(&path)?;
        fs::set_permissions(&path, Permissions::from_mode(0o600))?;
        let peer = async {
            let (mut socket, _) = listener.accept().await?;
            write(&socket, &"other service", MAX_REQUEST).await?;
            assert_eq!(socket.read(&mut [0]).await?, 0);
            Ok(())
        };
        let client = async {
            let power = Request::Power {
                node: 4,
                endpoint: 1,
                on: false,
            };
            let error = forward_at(&path, power, |_| Ok(())).await.unwrap_err();
            assert!(error.to_string().contains("protocol"));
            Ok(())
        };
        block_on(within(IO_LIMIT, try_zip(peer, client)))?;
        Ok(())
    }

    #[test]
    fn watch_clients_do_not_block_commands_or_cause_retries() -> Result<()> {
        let (_dir, path) = fixture()?;
        let server = Server::bind_at(&path)?;
        let scenario = async {
            let mut watchers = Vec::new();
            for index in 0..3 {
                let socket = submit(&path, &Request::Watch).await?;
                let ready: Reply = read(&socket, MAX_RESPONSE, IO_LIMIT).await?;
                if index == 2 {
                    assert!(ready.is_err());
                } else {
                    assert_eq!(ready, Ok(Vec::new()));
                    watchers.push(socket);
                }
            }
            let mut lines = Vec::new();
            let request = Request::Read { node: 8 };
            let (used, ()) = try_zip(
                forward_at(&path, request.clone(), |line| {
                    lines.push(line.to_owned());
                    Ok(())
                }),
                async {
                    let (received, _, reply) = server.next().await?.into_parts();
                    assert_eq!(received, request);
                    reply.reply(Ok(vec!["one".into(), "two".into()]));
                    server.publish("motion");
                    Ok(())
                },
            )
            .await?;
            assert!(used);
            assert_eq!(lines, ["one", "two"]);
            for stream in watchers {
                let reply: Reply = read(&stream, MAX_RESPONSE, IO_LIMIT).await?;
                assert_eq!(reply, Ok(vec!["motion".into()]));
            }
            // The runner got the command, but its reply was lost. The client
            // must propagate an error rather than request direct dispatch.
            for request in [
                Request::Power {
                    node: 4,
                    endpoint: 1,
                    on: true,
                },
                Request::Pair {
                    code: "fixture".into(),
                },
            ] {
                let (result, ()) = futures_lite::future::zip(
                    forward_at(&path, request.clone(), |_| Ok(())),
                    async {
                        assert_eq!(server.next().await.unwrap().request, request);
                    },
                )
                .await;
                assert!(result.is_err());
                assert!(!result.unwrap_err().to_string().contains("fixture"));
            }
            assert!(server.pending.is_empty());
            Ok(())
        };
        block_on(within(IO_LIMIT, or(server.serve(), scenario)))
    }

    #[test]
    fn long_operations_and_watches_leave_room_for_a_waiting_client() -> Result<()> {
        let (_dir, path) = fixture()?;
        let server = Server::bind_at(&path)?;
        let scenario = async {
            let mut watchers = Vec::new();
            for _ in 0..2 {
                let stream = submit(&path, &Request::Watch).await?;
                assert_eq!(
                    read::<Reply>(&stream, MAX_RESPONSE, IO_LIMIT).await?,
                    Ok(vec![])
                );
                watchers.push(stream);
            }
            let mut active = Vec::new();
            for request in [
                Request::Pair {
                    code: "fixture".into(),
                },
                Request::Read { node: 5 },
            ] {
                let stream = submit(&path, &request).await?;
                let (received, _, reply) = server.next().await?.into_parts();
                assert_eq!(received, request);
                active.push((stream, reply));
            }
            let waiting = submit(&path, &Request::Nodes).await?;
            let (stream, reply) = active.pop().unwrap();
            reply.reply(Ok(vec![]));
            assert_eq!(
                read::<Reply>(&stream, MAX_RESPONSE, IO_LIMIT).await?,
                Ok(vec![])
            );
            let (received, _, reply) = server.next().await?.into_parts();
            assert_eq!(received, Request::Nodes);
            reply.reply(Ok(vec!["online".into()]));
            assert_eq!(
                read::<Reply>(&waiting, MAX_RESPONSE, IO_LIMIT).await?,
                Ok(vec!["online".into()])
            );
            Ok(())
        };
        block_on(within(IO_LIMIT, or(server.serve(), scenario)))
    }

    #[test]
    fn disconnect_after_dispatch_reaches_the_power_handler() -> Result<()> {
        let (_dir, path) = fixture()?;
        let server = Server::bind_at(&path)?;
        let scenario = async {
            let request = Request::Power {
                node: 4,
                endpoint: 1,
                on: true,
            };
            let before = Instant::now();
            let socket = submit(&path, &request).await?;
            let (received, queued, responder) = server.next().await?.into_parts();
            assert_eq!(received, request);
            assert!((before..=Instant::now()).contains(&queued));
            drop(socket);
            responder.closed().await;
            assert!(server.pending.is_empty());
            Ok(())
        };
        block_on(within(IO_LIMIT, or(server.serve(), scenario)))
    }

    #[test]
    fn saturated_dispatch_expires_without_a_free_handler_and_preserves_receipt_time() -> Result<()>
    {
        let (_dir, path) = fixture()?;
        let server = Server::bind_at(&path)?;
        block_on(within(IO_LIMIT, async {
            let power = Request::Power {
                node: 4,
                endpoint: 1,
                on: true,
            };
            let old = Instant::now() - QUEUE_LIMIT;
            assert_eq!(
                server.dispatch(power.clone(), old).await?,
                Err(EXPIRED.into())
            );

            // A handler becomes available. Only the second command can run,
            // and it retains its time of receipt, not its time of dispatch.
            let at = Instant::now() - Duration::from_millis(250);
            let (result, ()) = try_zip(server.dispatch(power.clone(), at), async {
                let (received, queued, responder) = server.next().await?.into_parts();
                assert_eq!(received, power);
                assert_eq!(queued, at);
                responder.reply(Ok(vec!["confirmed".into()]));
                Ok(())
            })
            .await?;
            assert_eq!(result, Ok(vec!["confirmed".into()]));
            assert!(server.pending.is_empty());
            Ok(())
        }))
    }

    #[test]
    fn watch_filter_uses_the_complete_node_prefix() -> Result<()> {
        let mut bytes = Vec::new();
        {
            let mut emit = output(&mut bytes, Some(4));
            for line in [
                "node 40  on",
                "node 4 on",
                "other node 4  on",
                "node 4  off",
            ] {
                emit(line)?;
            }
        }
        assert_eq!(bytes, b"node 4  off\n");
        output(&mut bytes, None)("node 40  on")?;
        assert!(bytes.ends_with(b"node 40  on\n"));
        Ok(())
    }

    #[test]
    fn pairing_and_refresh_are_forwarded_with_bounded_private_setup_data() -> Result<()> {
        let (_dir, path) = fixture()?;
        let server = Server::bind_at(&path)?;
        let scenario = async {
            for request in [
                Request::Pair {
                    code: "Q".repeat(MAX_CODE),
                },
                Request::Refresh { node: 5 },
            ] {
                assert!(!format!("{request:?}").contains("QQ"));
                let (used, ()) = try_zip(forward_at(&path, request.clone(), |_| Ok(())), async {
                    let (received, _, reply) = server.next().await?.into_parts();
                    assert_eq!(received, request);
                    reply.reply(Ok(vec![]));
                    Ok(())
                })
                .await?;
                assert!(used);
            }
            let bad = Request::Pair {
                code: "Q".repeat(MAX_CODE + 1),
            };
            let error = forward_at(&path, bad.clone(), |_| Ok(()))
                .await
                .unwrap_err();
            assert!(!error.to_string().contains("QQ"));
            // Enforce the same cap independently on the server.
            let socket = Stream::connect(&path).await?;
            let _: String = read(&socket, MAX_REQUEST, IO_LIMIT).await?;
            write(&socket, &bad, MAX_REQUEST).await?;
            let reply: Reply = read(&socket, MAX_RESPONSE, IO_LIMIT).await?;
            assert!(!reply.unwrap_err().contains("QQ"));
            assert!(server.pending.is_empty());
            Ok(())
        };
        block_on(within(IO_LIMIT, or(server.serve(), scenario)))
    }

    #[test]
    fn invalid_partial_and_oversized_frames_are_rejected() -> Result<()> {
        block_on(async {
            for invalid in [
                serde_json::json!({"share": {"node": 5}}),
                serde_json::json!({"read": {"node": 5, "extra": true}}),
            ] {
                let (a, b) = Stream::pair()?;
                write(&a, &invalid, MAX_REQUEST).await?;
                assert!(read::<Request>(&b, MAX_REQUEST, IO_LIMIT).await.is_err());
            }
            let (mut a, b) = Stream::pair()?;
            a.write_all(&u32::MAX.to_be_bytes()).await?;
            assert!(read::<Request>(&b, MAX_REQUEST, IO_LIMIT).await.is_err());
            a.write_all(&[0]).await?;
            let err = read::<Request>(&b, MAX_REQUEST, Duration::from_millis(20))
                .await
                .unwrap_err();
            assert!(err.to_string().contains("timed out"));
            assert!(
                write(&a, &"a".repeat(MAX_RESPONSE), MAX_RESPONSE)
                    .await
                    .is_err()
            );
            Ok(())
        })
    }

    #[test]
    fn backpressure_drops_slow_watches_and_skips_old_commands() -> Result<()> {
        let (_dir, path) = fixture()?;
        let server = Server::bind_at(&path)?;
        let watcher = server.subscribe().unwrap();
        for _ in 0..33 {
            server.publish("line");
        }
        assert!(watcher.is_closed());
        let queue = |request, age| {
            let (response, rx) = bounded(1);
            let (admitted, started) = bounded(1);
            server
                .calls
                .try_send(Call {
                    request,
                    queued: Instant::now() - age,
                    admitted,
                    response,
                })
                .unwrap();
            (rx, started)
        };
        let power = Request::Power {
            node: 4,
            endpoint: 1,
            on: false,
        };
        let expired = queue(power.clone(), QUEUE_LIMIT * 2);
        drop(queue(power, Duration::ZERO));
        let _live = queue(Request::Nodes, Duration::ZERO);
        assert_eq!(
            block_on(within(IO_LIMIT, server.next()))?.request,
            Request::Nodes
        );
        assert!(expired.0.try_recv()?.is_err());
        Ok(())
    }
}
