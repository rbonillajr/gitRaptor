//! The channel client library (TS-GRP-004, ADR-GRP-005 § 3 and § 5; INF-CKP-001 Entrega 2b,
//! ADR-CKP-003 Enmienda 2026-10-08), shared by `raptor`, its TUI and `raptor-mcp`.
//!
//! Connects to the daemon's channel and greets it. Before sending anything it checks the
//! socket's folder and the server's user (L-06, [`transport::connect`]). If no daemon runs,
//! [`ensure_daemon_with`] asks a [`Launch`] to start one and waits for the handshake; an
//! older daemon is replaced by asking it to stop, which it accepts only from the installed
//! binary (SEC-13). How a daemon is started (the login autostart, a clean environment, the
//! instance lock) is the engine's knowledge: `crates/core` implements [`Launch`], and this
//! module never launches a process.

use std::collections::{BTreeSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::PROTOCOL_VERSION;
use crate::messages::{ClientKind, HelloResult, IncompatibleData, StopResult};
use crate::rpc::{ErrorObject, Notification, Response, ServerMessage};

#[cfg(any(unix, windows))]
use {
    crate::clock::monotonic_ns,
    crate::framing::{FrameError, MAX_MESSAGE_BYTES, read_frame_resumable},
    crate::messages::{Hello, NoParams, ReplaceParams},
    crate::methods,
    crate::rpc::{Id, Request, code},
    std::io::{BufRead, BufReader, Write},
    std::time::Instant,
};

pub mod ensure;
pub mod installed;
pub mod peer;
pub mod transport;

/// How long a client waits, from launching the daemon to a completed handshake. A cold start
/// is the first execution of the binary: on a loaded macOS runner the system's first-run
/// checks and the profile creation took more than the 5 s this used to be, and the client
/// reported "did not start in time" for a daemon that was only slow. A healthy start returns
/// as soon as the socket answers, so the margin costs nothing; only a daemon that never
/// comes up waits this long before the error.
pub const START_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a call waits for its answer.
#[cfg(any(unix, windows))]
pub const CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a call to a method that writes to a repo waits for its answer: an install or a
/// restore runs Git and syncs files, and on a loaded machine takes longer than a read.
#[cfg(any(unix, windows))]
pub const WRITE_CALL_TIMEOUT: Duration = Duration::from_secs(120);

/// The time `method` is given to answer.
#[cfg(any(unix, windows))]
fn call_timeout(method: &str) -> Duration {
    let writes = crate::methods::METHODS
        .iter()
        .any(|m| m.name == method && m.writes != crate::methods::RepoWrite::None);
    if writes {
        WRITE_CALL_TIMEOUT
    } else {
        CALL_TIMEOUT
    }
}

/// Why the channel cannot run on this platform: there is no transport with
/// access control for it (neither a Unix socket nor a Windows named pipe).
/// Never a channel without access control (fail-closed).
pub const TRANSPORT_UNSUPPORTED: &str =
    "the local channel is not supported on this platform (no transport with access control)";

/// Why talking to the daemon failed.
#[derive(Debug)]
pub enum ClientError {
    /// No daemon is listening (no socket, or a stale one).
    NotRunning,
    /// The daemon speaks an older protocol and could not be replaced.
    Incompatible(IncompatibleData),
    /// The daemon speaks a newer protocol: this client must be updated.
    ClientTooOld(IncompatibleData),
    /// The daemon answered with an error.
    Rpc(ErrorObject),
    /// The daemon did not complete the handshake in time.
    StartTimeout,
    Io(io::Error),
    /// The daemon sent something that is not the contract.
    Protocol(&'static str),
    Unsupported(&'static str),
    /// This platform has no channel transport yet (Windows): there is no
    /// channel at all rather than one without access control.
    TransportUnsupported,
    /// The socket's folder is not private, or the server runs as another
    /// user (SEC-01, L-06): nothing was sent.
    ChannelRejected,
    /// Starting a daemon failed (spawning it, or the service manager): the engine is
    /// unavailable, which is not a rejected channel.
    Launch(io::Error),
    /// The channel server failed the caller's check of who it is (the
    /// Guardrails hook client, ADR-GRD-003 § 4).
    NotAuthentic,
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRunning => write!(f, "the GitRaptor daemon is not running"),
            Self::Incompatible(d) => write!(
                f,
                "the running daemon speaks protocol {} and could not be replaced",
                d.daemon_protocol
            ),
            Self::ClientTooOld(d) => write!(
                f,
                "the running daemon ({}) is newer than this client; update GitRaptor",
                d.binary_version
            ),
            Self::Rpc(err) => write!(f, "{err}"),
            Self::StartTimeout => write!(f, "the GitRaptor daemon did not start in time"),
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::Protocol(what) => write!(f, "unexpected message from the daemon: {what}"),
            Self::Unsupported(what) => write!(f, "not supported: {what}"),
            Self::TransportUnsupported => f.write_str(TRANSPORT_UNSUPPORTED),
            Self::Launch(err) => write!(f, "the GitRaptor daemon could not be started: {err}"),
            Self::ChannelRejected => write!(
                f,
                "the GitRaptor channel was rejected: its folder or its server is not this user's"
            ),
            Self::NotAuthentic => f.write_str("the channel server could not be verified"),
        }
    }
}

impl std::error::Error for ClientError {}

impl From<io::Error> for ClientError {
    fn from(err: io::Error) -> Self {
        match err.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => Self::NotRunning,
            io::ErrorKind::PermissionDenied => Self::ChannelRejected,
            _ => Self::Io(err),
        }
    }
}

impl From<ErrorObject> for ClientError {
    fn from(err: ErrorObject) -> Self {
        Self::Rpc(err)
    }
}

/// Where and how to connect: the inputs of [`ensure_daemon_with`]. The caller resolves the
/// runtime folder (the profile is the engine's knowledge).
#[derive(Debug, Clone)]
pub struct Connect {
    /// The profile's runtime folder: the socket's, or the key of the pipe's name.
    pub runtime: PathBuf,
    pub kind: ClientKind,
    pub protocol: u32,
    /// From launch to completed handshake.
    pub start_timeout: Duration,
    /// The capabilities this binary understands (ADR-GRP-016 § 1): a daemon
    /// of the same protocol that lacks one is replaced. Every one of the
    /// contract; tests play a newer binary with more.
    pub capabilities: Vec<&'static str>,
}

impl Connect {
    pub fn new(runtime: PathBuf, kind: ClientKind) -> Self {
        Self {
            runtime,
            kind,
            protocol: PROTOCOL_VERSION,
            start_timeout: START_TIMEOUT,
            capabilities: crate::capability::all().map(|c| c.name).collect(),
        }
    }
}

/// Starts a daemon and waits for an old one to go: the engine's side of the on-demand start
/// (ADR-GRP-005 § 3, SEC-10). `crates/core` implements it; this module only calls it.
pub trait Launch: Send {
    /// Starts a daemon in the background. [`ClientError::NotRunning`] when this client
    /// never starts one.
    fn launch(&mut self) -> Result<(), ClientError>;
    /// Waits up to `timeout` until a daemon that agreed to stop released its instance lock.
    fn wait_released(&mut self, timeout: Duration) -> bool;
}

/// A client that never starts a daemon (tests, and whoever must not).
#[derive(Debug, Clone, Copy, Default)]
pub struct NeverLaunch;

impl Launch for NeverLaunch {
    fn launch(&mut self) -> Result<(), ClientError> {
        Err(ClientError::NotRunning)
    }

    fn wait_released(&mut self, _timeout: Duration) -> bool {
        false
    }
}

/// A greeted connection to the daemon. On Windows it cannot be built.
#[cfg_attr(not(any(unix, windows)), allow(dead_code))]
pub struct Client {
    #[cfg(any(unix, windows))]
    stream: transport::Stream,
    #[cfg(any(unix, windows))]
    reader: BufReader<transport::Stream>,
    next_id: u64,
    /// Notifications read while waiting for an answer, with the
    /// [`monotonic_ns`] reading taken when their frame was read.
    notifications: VecDeque<(u64, Notification)>,
    /// Ids sent with [`Client::submit`] whose answer has not been settled yet.
    pending: BTreeSet<u64>,
    /// Answers to pending ids that a [`Client::call`] read while waiting for its own.
    replies: VecDeque<(u64, Response)>,
    hello: HelloResult,
    /// What `connection.accept` answered; empty when none was sent.
    accepted: Vec<String>,
    /// The part of a frame read before a timeout, kept for the next read: dropping it would
    /// leave the stream in the middle of a line.
    #[cfg(any(unix, windows))]
    partial: Vec<u8>,
    #[cfg(any(unix, windows))]
    partial_too_large: bool,
}

/// A message from the daemon with the moment it was read
/// (`t_client_recv`, ADR-CKP-003 § 6), before it is decoded.
#[derive(Debug)]
pub enum Incoming {
    /// A notification read while a call waited for its answer, already decoded.
    Buffered {
        recv_ns: u64,
        notification: Notification,
    },
    /// A complete frame, not decoded yet: decoding counts in the client's budget.
    Frame { recv_ns: u64, bytes: Vec<u8> },
    /// The answer to a [`Client::submit`] that a [`Client::call`] read first, already decoded.
    Reply { recv_ns: u64, response: Response },
}

/// How many [`Client::submit`] requests may wait for their answer at once.
const MAX_PENDING: usize = 8;

/// Outcome of a handshake on an open connection.
#[cfg(any(unix, windows))]
enum Greeting {
    Ready(HelloResult),
    Incompatible(IncompatibleData),
}

impl Client {
    /// Connects and greets. Does not start a daemon.
    #[cfg(any(unix, windows))]
    pub fn connect(runtime: &Path, kind: ClientKind, protocol: u32) -> Result<Self, ClientError> {
        let mut client = Self::open_at(runtime)?;
        match client.greet(kind, protocol)? {
            Greeting::Ready(hello) => {
                client.hello = hello;
                client.accept_capabilities(kind)?;
                Ok(client)
            }
            Greeting::Incompatible(data) if data.daemon_protocol < protocol => {
                Err(ClientError::Incompatible(data))
            }
            Greeting::Incompatible(data) => Err(ClientError::ClientTooOld(data)),
        }
    }

    #[cfg(not(any(unix, windows)))]
    pub fn connect(
        _runtime: &Path,
        _kind: ClientKind,
        _protocol: u32,
    ) -> Result<Self, ClientError> {
        Err(ClientError::TransportUnsupported)
    }

    /// Connects to the channel in a runtime folder fixed beforehand (the constant of a
    /// Guardrails dispatcher, ADR-GRD-003 § 4). Before sending anything, `verify` gets the
    /// server's pid as the kernel reports it; if it refuses, nothing is sent
    /// ([`ClientError::NotAuthentic`]). Does not start a daemon.
    #[cfg(any(unix, windows))]
    pub fn connect_runtime(
        runtime: &Path,
        kind: ClientKind,
        protocol: u32,
        verify: impl FnOnce(u32) -> bool,
    ) -> Result<Self, ClientError> {
        let mut client = Self::open_at(runtime)?;
        let pid = peer::peer_cred(&client.stream)?.pid;
        if !verify(pid) {
            return Err(ClientError::NotAuthentic);
        }
        match client.greet(kind, protocol)? {
            Greeting::Ready(hello) => {
                client.hello = hello;
                client.accept_capabilities(kind)?;
                Ok(client)
            }
            Greeting::Incompatible(data) if data.daemon_protocol < protocol => {
                Err(ClientError::Incompatible(data))
            }
            Greeting::Incompatible(data) => Err(ClientError::ClientTooOld(data)),
        }
    }

    #[cfg(not(any(unix, windows)))]
    pub fn connect_runtime(
        _runtime: &Path,
        _kind: ClientKind,
        _protocol: u32,
        _verify: impl FnOnce(u32) -> bool,
    ) -> Result<Self, ClientError> {
        Err(ClientError::TransportUnsupported)
    }

    #[cfg(any(unix, windows))]
    fn open_at(runtime: &Path) -> Result<Self, ClientError> {
        Self::over(transport::connect(runtime)?)
    }

    #[cfg(any(unix, windows))]
    fn over(stream: transport::Stream) -> Result<Self, ClientError> {
        let reader = BufReader::new(stream.try_clone()?);
        Ok(Self {
            stream,
            reader,
            next_id: 1,
            notifications: VecDeque::new(),
            pending: BTreeSet::new(),
            replies: VecDeque::new(),
            hello: HelloResult {
                protocol: 0,
                binary_version: String::new(),
                instance_id: String::new(),
                daemon_pid: 0,
                profile: crate::messages::ConnectionProfile::Full,
                max_message_bytes: 0,
                methods: Vec::new(),
                requester: None,
                capabilities: None,
            },
            accepted: Vec::new(),
            partial: Vec::new(),
            partial_too_large: false,
        })
    }

    #[cfg(any(unix, windows))]
    fn greet(&mut self, kind: ClientKind, protocol: u32) -> Result<Greeting, ClientError> {
        let hello = Hello {
            protocol,
            client: kind,
            client_version: env!("CARGO_PKG_VERSION").to_owned(),
        };
        match self.call::<_, HelloResult>(methods::HELLO, hello) {
            Ok(result) => Ok(Greeting::Ready(result)),
            Err(ClientError::Rpc(err)) if err.code == code::INCOMPATIBLE_PROTOCOL => {
                let data = err
                    .data
                    .and_then(|d| serde_json::from_value(d).ok())
                    .ok_or(ClientError::Protocol("incompatible without data"))?;
                Ok(Greeting::Incompatible(data))
            }
            Err(err) => Err(err),
        }
    }

    /// The pid of the process serving the open connection, as the kernel reports it; `None`
    /// when it cannot be read.
    pub fn peer_pid(&self) -> Option<u32> {
        #[cfg(any(unix, windows))]
        {
            peer::peer_cred(&self.stream).ok().map(|cred| cred.pid)
        }
        #[cfg(not(any(unix, windows)))]
        {
            None
        }
    }

    /// What the daemon said in the handshake.
    pub fn hello(&self) -> &HelloResult {
        &self.hello
    }

    /// The capabilities the daemon accepted in `connection.accept`; empty when the client sent
    /// none (nothing to ask) so a caller fails closed.
    pub fn accepted_capabilities(&self) -> &[String] {
        &self.accepted
    }

    /// Capabilities this binary understands that the daemon does not serve
    /// (ADR-GRP-016 § 1): the daemon is older than this binary. Empty for a
    /// daemon of protocol 5 to 8, which the protocol number replaces.
    pub fn missing_capabilities(&self, known: &[&'static str]) -> Vec<&'static str> {
        let Some(served) = &self.hello.capabilities else {
            return Vec::new();
        };
        known
            .iter()
            .copied()
            .filter(|k| !served.iter().any(|s| s == k))
            .collect()
    }

    /// Asks the daemon for the capabilities added after protocol 9 that this
    /// binary understands and the daemon serves; the legacy ones come with
    /// the protocol. Nothing to ask, nothing sent.
    #[cfg(any(unix, windows))]
    fn accept_capabilities(&mut self, kind: ClientKind) -> Result<(), ClientError> {
        let Some(served) = &self.hello.capabilities else {
            return Ok(());
        };
        let wanted: Vec<String> = crate::capability::all()
            .filter(|c| c.legacy.is_none() && served.iter().any(|s| s == c.name))
            // `raptor-mcp` never asks for names and emails (US-GRD-019).
            .filter(|c| !(kind == ClientKind::Mcp && c.name == methods::CAP_EVENTS_AUTHORSHIP.name))
            .map(|c| c.name.to_owned())
            .collect();
        if !wanted.is_empty() {
            let result: crate::capability::AcceptResult = self.call(
                methods::CONNECTION_ACCEPT,
                crate::capability::AcceptParams {
                    capabilities: wanted,
                },
            )?;
            self.accepted = result.capabilities;
        }
        Ok(())
    }

    /// Sends a request and waits for its answer. Notifications that arrive
    /// meanwhile are kept for [`Client::next_notification`].
    #[cfg(any(unix, windows))]
    pub fn call<P: Serialize, R: DeserializeOwned>(
        &mut self,
        method: &str,
        params: P,
    ) -> Result<R, ClientError> {
        let id = self.next_id;
        self.next_id += 1;
        self.send_line(&Request::new(id, method, params))?;
        let deadline = Instant::now() + call_timeout(method);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(ClientError::Io(io::ErrorKind::TimedOut.into()));
            }
            let frame = self
                .read_frame(Some(remaining))
                .map_err(read_timeout_as_such)?;
            let Some(bytes) = frame else {
                return Err(ClientError::Io(io::ErrorKind::UnexpectedEof.into()));
            };
            let recv_ns = monotonic_ns();
            match decode(&bytes)? {
                ServerMessage::Response(resp) if resp.id == Some(Id::Num(id)) => {
                    return Ok(resp.into_result()?);
                }
                // An error the daemon could not tie to a request (a frame
                // too large, a connection limit) answers this one.
                ServerMessage::Response(resp) if resp.id.is_none() => {
                    return Err(resp
                        .error
                        .map(ClientError::Rpc)
                        .unwrap_or(ClientError::Protocol("response without id")));
                }
                ServerMessage::Response(resp) => {
                    // An answer to another id is dropped unless a `submit` is waiting for it.
                    if let Some(Id::Num(other)) = resp.id
                        && self.pending.remove(&other)
                    {
                        self.replies.push_back((recv_ns, resp));
                    }
                }
                ServerMessage::Notification(n) => self.notifications.push_back((recv_ns, n)),
            }
        }
    }

    /// Sends a request without waiting for its answer and returns its id. The answer arrives
    /// through [`Client::next_incoming`]; whoever decodes it from a frame calls
    /// [`Client::settle`]. At most eight requests may be pending: one more is a
    /// [`ClientError::Protocol`].
    ///
    /// # Errors
    /// [`ClientError::Protocol`] over the pending limit; I/O errors from the write.
    #[cfg(any(unix, windows))]
    pub fn submit<P: Serialize>(&mut self, method: &str, params: P) -> Result<u64, ClientError> {
        if self.pending.len() >= MAX_PENDING {
            return Err(ClientError::Protocol("too many pending requests"));
        }
        let id = self.next_id;
        self.next_id += 1;
        self.send_line(&Request::new(id, method, params))?;
        self.pending.insert(id);
        Ok(id)
    }

    /// Forgets a pending id: its answer was decoded by the caller.
    pub fn settle(&mut self, id: u64) {
        self.pending.remove(&id);
    }

    /// Writes one raw line (tests use it to send malformed messages).
    #[cfg(any(unix, windows))]
    pub fn send_raw(&mut self, line: &[u8]) -> Result<(), ClientError> {
        self.stream.write_all(line)?;
        self.stream.write_all(b"\n")?;
        Ok(())
    }

    #[cfg(any(unix, windows))]
    fn send_line(&mut self, message: &impl Serialize) -> Result<(), ClientError> {
        let line = serde_json::to_vec(message).map_err(|_| ClientError::Protocol("encode"))?;
        self.send_raw(&line)
    }

    /// The next message from the daemon; `None` at end of stream.
    #[cfg(any(unix, windows))]
    pub fn read_message(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<Option<ServerMessage>, ClientError> {
        match self.read_frame(timeout)? {
            Some(bytes) => decode(&bytes).map(Some),
            None => Ok(None),
        }
    }

    /// The next complete frame, not decoded; `None` at end of stream.
    #[cfg(any(unix, windows))]
    fn read_frame(&mut self, timeout: Option<Duration>) -> Result<Option<Vec<u8>>, ClientError> {
        self.reader.get_ref().set_read_timeout(timeout)?;
        // A timeout can fall in the middle of a frame: what was read stays in `partial`.
        match read_frame_resumable(
            &mut self.reader,
            &mut self.partial,
            &mut self.partial_too_large,
            MAX_MESSAGE_BYTES,
        ) {
            Ok(true) => Ok(Some(std::mem::take(&mut self.partial))),
            Ok(false) => Ok(None),
            Err(FrameError::TooLarge) => Err(ClientError::Protocol("message too large")),
            Err(FrameError::Io(err)) => Err(ClientError::Io(err)),
        }
    }

    /// The next message, stamped with [`monotonic_ns`] as soon as its frame
    /// is read, waiting up to `timeout`. `None` on timeout; the end of the
    /// stream is an `UnexpectedEof` error.
    #[cfg(any(unix, windows))]
    pub fn next_incoming(&mut self, timeout: Duration) -> Result<Option<Incoming>, ClientError> {
        if let Some((recv_ns, notification)) = self.notifications.pop_front() {
            return Ok(Some(Incoming::Buffered {
                recv_ns,
                notification,
            }));
        }
        if let Some((recv_ns, response)) = self.replies.pop_front() {
            return Ok(Some(Incoming::Reply { recv_ns, response }));
        }
        match self.read_frame(Some(timeout)) {
            Ok(Some(bytes)) => Ok(Some(Incoming::Frame {
                recv_ns: monotonic_ns(),
                bytes,
            })),
            Ok(None) => Err(ClientError::Io(io::ErrorKind::UnexpectedEof.into())),
            Err(ClientError::Io(err))
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                Ok(None)
            }
            Err(err) => Err(err),
        }
    }

    /// The next notification, waiting up to `timeout`. `None` on timeout or
    /// end of stream.
    #[cfg(any(unix, windows))]
    pub fn next_notification(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<Notification>, ClientError> {
        if let Some((_, n)) = self.notifications.pop_front() {
            return Ok(Some(n));
        }
        match self.read_message(Some(timeout)) {
            Ok(Some(ServerMessage::Notification(n))) => Ok(Some(n)),
            Ok(Some(ServerMessage::Response(_))) | Ok(None) => Ok(None),
            Err(ClientError::Io(err))
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                Ok(None)
            }
            Err(err) => Err(err),
        }
    }

    /// Asks the daemon to stop. A reserved command: the daemon decides.
    #[cfg(any(unix, windows))]
    pub fn stop_daemon(&mut self) -> Result<StopResult, ClientError> {
        self.call(methods::DAEMON_STOP, NoParams {})
    }

    /// Reads lines until the daemon closes the connection (after a stop).
    #[cfg(any(unix, windows))]
    pub fn wait_closed(&mut self, timeout: Duration) -> bool {
        let _ = self.reader.get_ref().set_read_timeout(Some(timeout));
        let mut line = String::new();
        loop {
            line.clear();
            match self.reader.read_line(&mut line) {
                Ok(0) => return true,
                Ok(_) => {}
                Err(_) => return false,
            }
        }
    }
}

/// A frame as a message of the contract.
#[cfg(any(unix, windows))]
fn decode(bytes: &[u8]) -> Result<ServerMessage, ClientError> {
    serde_json::from_slice(bytes).map_err(|_| ClientError::Protocol("not a contract message"))
}

/// Whether a running daemon may be asked to step down (`daemon.replace`, SEC-13).
pub enum ReplacePolicy<'a> {
    /// Any daemon may be asked; the daemon itself accepts only the installed binary.
    Any,
    /// Only a daemon whose socket peer pid the function accepts: a caller that must never
    /// replace another installation's daemon (`raptor daemon ensure`, ADR-GRP-014 Enmienda
    /// DEP-DSK-5 § D2) asks whether the peer runs its own binary. A pid that cannot be read is
    /// refused without asking.
    OnlyIf(&'a mut dyn FnMut(u32) -> bool),
}

impl ReplacePolicy<'_> {
    #[cfg(any(unix, windows))]
    fn allows(&mut self, daemon: &Client) -> bool {
        match self {
            Self::Any => true,
            Self::OnlyIf(accept) => daemon.peer_pid().is_some_and(accept),
        }
    }
}

/// A connection from [`ensure_daemon_policy`] and what it took to get it.
pub struct Ensured {
    pub client: Client,
    /// A daemon was launched ([`Launch::launch`] was called).
    pub started: bool,
    /// A running daemon accepted to step down.
    pub replaced: bool,
}

/// Connects to the daemon, starting it through `launch` if needed (ADR-GRP-005 § 3) and
/// replacing an older one (SEC-13). `on_launch` is called right before a daemon is started,
/// so a client can say "starting the engine" apart from "connecting" (ADR-CKP-003 § 4).
/// Same as [`ensure_daemon_policy`] with [`ReplacePolicy::Any`].
#[cfg(any(unix, windows))]
pub fn ensure_daemon_with(
    connect: &Connect,
    launch: &mut dyn Launch,
    on_launch: &mut dyn FnMut(),
) -> Result<Client, ClientError> {
    ensure_daemon_policy(connect, launch, on_launch, ReplacePolicy::Any).map(|e| e.client)
}

/// Connects to the daemon like [`ensure_daemon_with`], asking `policy` before sending
/// `daemon.replace`. When the policy refuses a daemon of this protocol that lacks capabilities,
/// its connection is returned as is (the caller sees what it lacks with
/// [`Client::missing_capabilities`]); when it refuses an older daemon, the result is
/// [`ClientError::Incompatible`]. A refused daemon never receives `daemon.replace`.
#[cfg(any(unix, windows))]
pub fn ensure_daemon_policy(
    connect: &Connect,
    launch: &mut dyn Launch,
    on_launch: &mut dyn FnMut(),
    mut policy: ReplacePolicy<'_>,
) -> Result<Ensured, ClientError> {
    let mut replaced = false;
    match Client::connect(&connect.runtime, connect.kind, connect.protocol) {
        Ok(client)
            if client
                .missing_capabilities(&connect.capabilities)
                .is_empty() =>
        {
            return Ok(Ensured {
                client,
                started: false,
                replaced: false,
            });
        }
        // A daemon of this protocol but older than this binary: replaced if
        // it accepts (only from the installed binary); otherwise the client
        // goes on with what it was granted, as before capabilities.
        Ok(client) => match replace_same_protocol(connect, launch, client, &mut policy)? {
            Some(client) => {
                return Ok(Ensured {
                    client,
                    started: false,
                    replaced: false,
                });
            }
            None => replaced = true,
        },
        Err(ClientError::NotRunning) => {}
        Err(ClientError::Incompatible(data)) => {
            replaced = replace(connect, launch, &data, &mut policy)?;
        }
        Err(err) => return Err(err),
    }
    on_launch();
    launch.launch()?;
    let deadline = Instant::now() + connect.start_timeout;
    loop {
        match Client::connect(&connect.runtime, connect.kind, connect.protocol) {
            Ok(client) => {
                return Ok(Ensured {
                    client,
                    started: true,
                    replaced,
                });
            }
            Err(ClientError::NotRunning) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(ClientError::NotRunning) => return Err(ClientError::StartTimeout),
            Err(err) => return Err(err),
        }
    }
}

/// Windows: no transport yet. Every operation of a [`Client`] (which
/// cannot be constructed there) fails with [`ClientError::TransportUnsupported`].
#[cfg(not(any(unix, windows)))]
impl Client {
    pub fn call<P: Serialize, R: DeserializeOwned>(
        &mut self,
        _method: &str,
        _params: P,
    ) -> Result<R, ClientError> {
        Err(ClientError::TransportUnsupported)
    }

    pub fn send_raw(&mut self, _line: &[u8]) -> Result<(), ClientError> {
        Err(ClientError::TransportUnsupported)
    }

    pub fn read_message(
        &mut self,
        _timeout: Option<Duration>,
    ) -> Result<Option<ServerMessage>, ClientError> {
        Err(ClientError::TransportUnsupported)
    }

    pub fn next_notification(
        &mut self,
        _timeout: Duration,
    ) -> Result<Option<Notification>, ClientError> {
        Err(ClientError::TransportUnsupported)
    }

    pub fn next_incoming(&mut self, _timeout: Duration) -> Result<Option<Incoming>, ClientError> {
        Err(ClientError::TransportUnsupported)
    }

    pub fn submit<P: Serialize>(&mut self, _method: &str, _params: P) -> Result<u64, ClientError> {
        Err(ClientError::TransportUnsupported)
    }

    pub fn stop_daemon(&mut self) -> Result<StopResult, ClientError> {
        Err(ClientError::TransportUnsupported)
    }

    pub fn wait_closed(&mut self, _timeout: Duration) -> bool {
        false
    }
}

#[cfg(not(any(unix, windows)))]
pub fn ensure_daemon_with(
    connect: &Connect,
    _launch: &mut dyn Launch,
    _on_launch: &mut dyn FnMut(),
) -> Result<Client, ClientError> {
    Client::connect(&connect.runtime, connect.kind, connect.protocol)
}

#[cfg(not(any(unix, windows)))]
pub fn ensure_daemon_policy(
    connect: &Connect,
    _launch: &mut dyn Launch,
    _on_launch: &mut dyn FnMut(),
    _policy: ReplacePolicy<'_>,
) -> Result<Ensured, ClientError> {
    Client::connect(&connect.runtime, connect.kind, connect.protocol).map(|client| Ensured {
        client,
        started: false,
        replaced: false,
    })
}

/// Asks a daemon of this protocol that lacks capabilities of this binary
/// to step down for it (ADR-GRP-016 § 1). `Some(client)`: it or `policy` refused, go on
/// with that connection; `None`: it stopped and released its lock.
#[cfg(any(unix, windows))]
fn replace_same_protocol(
    connect: &Connect,
    launch: &mut dyn Launch,
    mut old: Client,
    policy: &mut ReplacePolicy<'_>,
) -> Result<Option<Client>, ClientError> {
    if !policy.allows(&old) {
        return Ok(Some(old));
    }
    let stop: Result<StopResult, ClientError> = old.call(
        methods::DAEMON_REPLACE,
        ReplaceParams {
            protocol: connect.protocol,
        },
    );
    match stop {
        Ok(stop) if stop.stopping => {}
        Ok(_) | Err(ClientError::Rpc(_)) => return Ok(Some(old)),
        Err(err) => return Err(err),
    }
    old.wait_closed(Duration::from_secs(10));
    if launch.wait_released(Duration::from_secs(10)) {
        Ok(None)
    } else {
        Err(ClientError::StartTimeout)
    }
}

/// Asks an older daemon to step down for this (installed) binary and waits
/// until it released the instance lock. `true` when it stepped down; `false` when a
/// compatible daemon already serves the channel. A daemon `policy` refuses is
/// [`ClientError::Incompatible`] and never asked.
#[cfg(any(unix, windows))]
fn replace(
    connect: &Connect,
    launch: &mut dyn Launch,
    data: &IncompatibleData,
    policy: &mut ReplacePolicy<'_>,
) -> Result<bool, ClientError> {
    let mut old = Client::open_at(&connect.runtime)?;
    match old.greet(connect.kind, connect.protocol)? {
        Greeting::Incompatible(_) => {}
        Greeting::Ready(_) => return Ok(false),
    }
    if !policy.allows(&old) {
        return Err(ClientError::Incompatible(data.clone()));
    }
    let stop: StopResult = old
        .call(
            methods::DAEMON_REPLACE,
            ReplaceParams {
                protocol: connect.protocol,
            },
        )
        .map_err(|err| match err {
            ClientError::Rpc(_) => ClientError::Incompatible(data.clone()),
            other => other,
        })?;
    if !stop.stopping {
        return Err(ClientError::Incompatible(data.clone()));
    }
    old.wait_closed(Duration::from_secs(10));
    if launch.wait_released(Duration::from_secs(10)) {
        Ok(true)
    } else {
        Err(ClientError::Incompatible(data.clone()))
    }
}

/// A read that outlives the socket's read timeout fails with `WouldBlock` (EAGAIN on Linux:
/// "Resource temporarily unavailable"), which hides what happened: the daemon did not answer
/// in time. Said as a timeout, so the message and any retry decision see the real cause.
#[cfg(any(unix, windows))]
fn read_timeout_as_such(err: ClientError) -> ClientError {
    match err {
        ClientError::Io(io_err) if io_err.kind() == io::ErrorKind::WouldBlock => {
            ClientError::Io(io::ErrorKind::TimedOut.into())
        }
        other => other,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    use super::*;

    #[test]
    fn a_method_that_writes_to_a_repo_is_given_longer_than_a_read() {
        use crate::methods::{GUARD_INSTALL, GUARD_STATUS, TM_RESTORE};
        assert_eq!(call_timeout(GUARD_INSTALL), WRITE_CALL_TIMEOUT);
        assert_eq!(call_timeout(TM_RESTORE), WRITE_CALL_TIMEOUT);
        assert_eq!(call_timeout(GUARD_STATUS), CALL_TIMEOUT);
        assert_eq!(call_timeout("not.a.method"), CALL_TIMEOUT);
    }

    #[test]
    fn a_read_timeout_is_reported_as_a_timeout_not_as_eagain() {
        let eagain = ClientError::Io(io::ErrorKind::WouldBlock.into());
        match read_timeout_as_such(eagain) {
            ClientError::Io(err) => assert_eq!(err.kind(), io::ErrorKind::TimedOut),
            other => panic!("{other:?}"),
        }
        let eof = ClientError::Io(io::ErrorKind::UnexpectedEof.into());
        assert!(matches!(
            read_timeout_as_such(eof),
            ClientError::Io(e) if e.kind() == io::ErrorKind::UnexpectedEof
        ));
    }

    /// A notification split across two writes with a read timeout in between (a loaded machine
    /// or a big frame) is delivered whole, and the next one is not read from its middle.
    #[test]
    fn a_read_timeout_inside_a_frame_does_not_corrupt_the_stream() {
        let (ours, mut daemon) = UnixStream::pair().unwrap();
        let mut client = Client::over(ours).unwrap();
        let note = r#"{"jsonrpc":"2.0","method":"events.notify","params":{"n":1}}"#;
        let (head, tail) = note.split_at(20);
        daemon.write_all(head.as_bytes()).unwrap();
        // Waits out the timeout with the line unfinished.
        let early = client.next_notification(Duration::from_millis(50)).unwrap();
        assert!(early.is_none());
        daemon.write_all(tail.as_bytes()).unwrap();
        daemon.write_all(b"\n").unwrap();
        daemon.write_all(note.as_bytes()).unwrap();
        daemon.write_all(b"\n").unwrap();
        for _ in 0..2 {
            let n = client
                .next_notification(Duration::from_secs(10))
                .unwrap()
                .expect("a notification");
            assert_eq!(n.method, "events.notify");
        }
    }

    /// The answer to a submitted request that a `call` reads while waiting for its own comes
    /// out of `next_incoming` as a `Reply`; one for an id nobody submitted is dropped.
    #[test]
    fn submit_keeps_replies_of_pending_ids() {
        use std::io::{BufRead, BufReader};
        let (ours, daemon) = UnixStream::pair().unwrap();
        let mut client = Client::over(ours).unwrap();
        let submitted = client
            .submit("diff.worktree", serde_json::json!({}))
            .unwrap();
        let mut daemon_reader = BufReader::new(daemon.try_clone().unwrap());
        let mut line = String::new();
        daemon_reader.read_line(&mut line).unwrap();
        let mut daemon = daemon;
        let stranger = submitted + 50;
        let called = submitted + 1;
        let answers = [
            format!(r#"{{"jsonrpc":"2.0","id":{stranger},"result":1}}"#),
            format!(r#"{{"jsonrpc":"2.0","id":{submitted},"result":2}}"#),
            format!(r#"{{"jsonrpc":"2.0","id":{called},"result":3}}"#),
        ];
        for answer in &answers {
            daemon.write_all(answer.as_bytes()).unwrap();
            daemon.write_all(b"\n").unwrap();
        }
        let got: u32 = client.call("x.y", serde_json::json!({})).unwrap();
        assert_eq!(got, 3);
        match client.next_incoming(Duration::from_millis(50)).unwrap() {
            Some(Incoming::Reply { response, .. }) => {
                assert_eq!(response.id, Some(Id::Num(submitted)));
            }
            other => panic!("{other:?}"),
        }
        assert!(
            client
                .next_incoming(Duration::from_millis(20))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn submit_is_bounded_and_settle_frees_a_slot() {
        let (ours, _daemon) = UnixStream::pair().unwrap();
        let mut client = Client::over(ours).unwrap();
        let first = client.submit("m", serde_json::json!({})).unwrap();
        for _ in 1..MAX_PENDING {
            client.submit("m", serde_json::json!({})).unwrap();
        }
        assert!(matches!(
            client.submit("m", serde_json::json!({})),
            Err(ClientError::Protocol(_))
        ));
        client.settle(first);
        client.submit("m", serde_json::json!({})).unwrap();
    }
}
