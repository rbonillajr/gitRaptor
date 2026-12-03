//! The connection loop between the app and the engine, on its own thread.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gitraptor_api::clock;
use gitraptor_api::discovery::{CandidateView, CandidatesResult};
use gitraptor_api::display::{NAME_MAX_CHARS, TEXT_MAX_CHARS, visible};
use gitraptor_api::event::{self, RESERVED_AUDIT};
use gitraptor_api::graph::{GRAPH_DEADLINE_MS, GraphLanes, GraphParams};
use gitraptor_api::guard::{GuardLogParams, GuardLogResult, GuardRepoParams, GuardStatus};
use gitraptor_api::messages::{
    ConnectionProfile, McpSnapshot, RepoAddOutcome, RepoAddResult, ResyncNotification,
    ResyncReason as ApiResync, SessionsListParams, SessionsListResult, Snapshot, UnsubscribeParams,
    WorktreeStateData, WorktreeStatus, WorktreeView,
};
use gitraptor_api::methods::{self, CAP_DISCOVERY_EVENTS, CAP_SCOPE_ACTIVITY};
use gitraptor_api::prediction::{
    ListPredictionParams, PairDetail, PredictionChanged, PredictionPage,
};
use gitraptor_api::rpc::{Notification, code};
use gitraptor_api::scope::{
    RepoLocateResult, Scope, ScopeEventNotification, ScopeResyncNotification, ScopeSnapshot,
    ScopeSnapshotParams, ScopeSubscribeParams, ScopeSubscribeResult,
};
use serde_json::{Value, json};

use super::add_target::{self, AddTarget};
use super::exception_command;
use super::ingest;
use super::launcher;
use super::link::{
    ConnectFailure, Connector, Incompatibility, IncompatibilityKind, Link, LinkError,
    REQUIRED_CAPABILITIES,
};
use super::prediction::PredictionTracker;
use super::seq::{SeqTrack, Verdict};
use super::shell_command;
use super::wire::{
    AddOutcome, AddRejection, CandidateDto, ConnState, EngineMessage, GraphUnavailableReason,
    GuardUnavailableCause, IncompatibleAction, IncompatibleWhich, RepoAddResultDto, ResyncReason,
    StoppedReason, TargetNoneCause, TargetState, stop_command,
};
use super::write_gate::{self, SharedMode, WriteMode};

/// Where the supervisor delivers its messages.
pub enum Sink {
    Channel(tauri::ipc::Channel<EngineMessage>),
    Collect(Sender<EngineMessage>),
}

impl Sink {
    /// Delivers `msg`; a listener that is gone is ignored (the next `watch` replaces it).
    pub fn send(&self, msg: EngineMessage) {
        match self {
            Self::Channel(channel) => drop(channel.send(msg)),
            Self::Collect(tx) => drop(tx.send(msg)),
        }
    }
}

/// An order for the supervisor thread.
pub enum HubCmd {
    Watch(Sink),
    Retry {
        start: bool,
    },
    Open {
        repo_id: String,
    },
    GuardBlocks {
        repo_id: String,
    },
    Shutdown,
    /// The folder the native dialog returned, as a string.
    Pick {
        path: String,
    },
    PickCandidate {
        candidate_id: String,
    },
    PickCancelled {
        cause: super::wire::TargetNoneCause,
    },
    RepoAdd {
        target_id: String,
        token: super::write_gate::WriteToken,
    },
}

impl HubCmd {
    /// Whether the order writes. Exhaustive on purpose: a new order does not compile until
    /// someone decides whether it writes.
    #[must_use]
    pub fn is_write(&self) -> bool {
        match self {
            Self::RepoAdd { .. } => true,
            Self::Watch(_)
            | Self::Retry { .. }
            | Self::Open { .. }
            | Self::GuardBlocks { .. }
            | Self::Shutdown
            | Self::Pick { .. }
            | Self::PickCandidate { .. }
            | Self::PickCancelled { .. } => false,
        }
    }
}

/// The running supervisor: dropping it shuts the thread down and waits for it.
pub struct SupervisorHandle {
    tx: Sender<HubCmd>,
    thread: Option<JoinHandle<()>>,
}

impl SupervisorHandle {
    /// Sends an order; `false` when the thread is gone.
    pub fn send(&self, cmd: HubCmd) -> bool {
        self.tx.send(cmd).is_ok()
    }

    /// Shuts the thread down and waits for it.
    pub fn join(mut self) {
        self.stop();
    }

    /// Asks the thread to end and lets go of it: an in-flight connect or call must not hold the
    /// process exit.
    pub fn shutdown_detached(mut self) {
        drop(self.tx.send(HubCmd::Shutdown));
        drop(self.thread.take());
    }

    fn stop(&mut self) {
        drop(self.tx.send(HubCmd::Shutdown));
        if let Some(thread) = self.thread.take() {
            drop(thread.join());
        }
    }
}

impl Drop for SupervisorHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Starts the supervisor thread.
pub fn spawn(
    connector: Box<dyn Connector>,
    own_raptor: Option<PathBuf>,
    sink: Sink,
) -> SupervisorHandle {
    spawn_with_mode(connector, own_raptor, sink, Arc::new(SharedMode::new()))
}

/// Starts the supervisor thread, which publishes the write mode of each session in `mode`.
pub fn spawn_with_mode(
    connector: Box<dyn Connector>,
    own_raptor: Option<PathBuf>,
    sink: Sink,
    mode: Arc<SharedMode>,
) -> SupervisorHandle {
    let (tx, rx) = mpsc::channel();
    let thread = thread::Builder::new()
        .name("gitraptor-engine".to_owned())
        .spawn(move || run(connector, own_raptor, sink, mode, rx))
        .ok();
    SupervisorHandle { tx, thread }
}

/// The wait before reconnection attempt `attempt` (1-based): 250 ms doubling, capped at 5 s.
pub fn backoff(attempt: u32) -> Duration {
    let exp = attempt.saturating_sub(1).min(5);
    Duration::from_millis(250 * (1u64 << exp)).min(Duration::from_secs(5))
}

/// How long the supervisor reads the link before it looks at its orders again.
const READ_SLICE: Duration = Duration::from_millis(20);

/// Failed attempts after a live connection that still read as "reconnecting", not "stopped".
const LOST_GRACE_ATTEMPTS: u32 = 4;

/// How a session with the engine ended.
enum End {
    /// The link closed: try again, starting the wait from the first step.
    Reconnect,
    /// The engine dropped this client (`events.resync`): the wait keeps growing.
    Streak,
    /// The engine cannot be used: show why, then keep trying.
    Failed(ConnectFailure),
    /// The user asked to connect now.
    Retry(bool),
    Shutdown,
}

/// What the supervisor knows between sessions: the listener and the last things it told it.
struct Ctx {
    sink: Sink,
    own_raptor: Option<PathBuf>,
    last_conn: Option<EngineMessage>,
    last_session: Option<EngineMessage>,
    last_engine_only: Option<EngineMessage>,
    discovered: Vec<CandidateDto>,
    /// Wall time (ms) of the last `live`, while it lasts.
    live_wall: Option<u64>,
    /// Wall time (ms) since which the data may be old.
    stale: Option<u64>,
    resync: Option<ResyncReason>,
    /// The last incompatibility shown, to keep what an attempt that lost its details had.
    last_incompat: Option<Incompatibility>,
    /// The repo the window follows (raw id): it survives reconnections until the engine drops it.
    open: Option<String>,
    /// Raw paths of the repos of the last global snapshot.
    global_roots: Vec<PathBuf>,
    /// Whether the engine of the current connection lists `graph.lanes` in `hello.methods`.
    graph_offered: bool,
    /// The write mode `EngineHub` reads; `ReadOnly` whenever there is no session.
    write_mode: Arc<SharedMode>,
    /// The folder waiting to be added, if any: one at a time, for this session only.
    target: Option<AddTarget>,
    /// `(candidateId, raw path)` of the discovered list the webview has, for this session only.
    discovered_raw: Vec<(String, String)>,
    /// When the last `repo.add` of this session was asked.
    last_add_at: Option<Instant>,
}

/// Least time between two `repo.add` of one session.
const ADD_MIN_GAP: Duration = Duration::from_secs(5);

/// The open repo's scope on one connection.
#[derive(Default)]
struct RepoScope {
    track: SeqTrack,
    /// The engine's subscription id, to cancel it when the window moves to another repo.
    subscription: Option<u32>,
    /// The predicted pairs and which ones still lack their detail.
    tracker: PredictionTracker,
    /// Since when something is waiting to be asked of the engine (the debounce of D2).
    pending_since: Option<Instant>,
    /// Changes every time the scope is taken again: a cursor walk that sees it move is stale, so
    /// two walks never run at once.
    generation: u64,
    /// Raw paths of the open repo and its worktrees.
    roots: Vec<PathBuf>,
    /// Raw path of the open repo, the one `guard.status` and `guard.log` are asked with. It never
    /// leaves the backend.
    raw_path: Option<String>,
    /// The `raptor` the copyable commands name, decided when the repo was taken.
    raptor: Option<PathBuf>,
    /// When the last guard read ended.
    last_guard_read: Option<Instant>,
    /// When the one joined read of the `reserved.audit` events that arrived meanwhile is due.
    guard_reread_after: Option<Instant>,
    /// What is known of the lanes graph of the open repo.
    graph: GraphTrack,
}

/// Least time between two `graph.lanes` queries.
const GRAPH_MIN_GAP: Duration = Duration::from_secs(1);

/// Extra wait, past the daemon's own deadline, for the answer of a cancelled query.
const GRAPH_CANCEL_GRACE: Duration = Duration::from_millis(500);

/// The lanes graph of the open repo: one query at a time, spaced by the time the last one took,
/// and the connection's single query slot kept until a cancelled query answers.
#[derive(Default)]
struct GraphTrack {
    /// The graph may have changed since it was last asked.
    stale: bool,
    /// The request in flight and when it was sent.
    inflight: Option<(u64, Instant)>,
    /// A request cancelled when the window left its repo, and until when its answer is awaited:
    /// the daemon frees the connection's slot only when it answers.
    awaiting: Option<(u64, Instant)>,
    last_sent: Option<Instant>,
    last_duration: Duration,
    /// Head and divergence of each worktree, by key, as the last snapshot or event said.
    heads: BTreeMap<String, String>,
    unsupported_told: bool,
}

impl GraphTrack {
    /// Least time between the last send and the next one: `max(1 s, 2 x last duration)`.
    fn spacing(&self) -> Duration {
        (self.last_duration * 2).max(GRAPH_MIN_GAP)
    }

    /// The track of what comes next (another repo, or the same one taken again): the request in
    /// flight is cancelled and its answer awaited, so the next query never meets `query-busy`.
    fn abandon(self, link: &mut dyn Link) -> Self {
        let mut awaiting = self.awaiting;
        if let Some((id, _)) = self.inflight {
            link.cancel(id);
            let wait = Duration::from_millis(GRAPH_DEADLINE_MS) + GRAPH_CANCEL_GRACE;
            awaiting = Some((id, Instant::now() + wait));
        }
        Self {
            awaiting,
            ..Self::default()
        }
    }

    /// Takes `worktrees` as the known heads; whether they differ from the ones known before.
    fn heads_changed(&mut self, worktrees: &[WorktreeView]) -> bool {
        let heads = lane_heads(worktrees);
        let changed = heads != self.heads;
        self.heads = heads;
        changed
    }
}

/// The part of each worktree that decides its lane: head and divergence, by worktree key.
fn lane_heads(worktrees: &[WorktreeView]) -> BTreeMap<String, String> {
    worktrees
        .iter()
        .map(|w| {
            let signature = match &w.status {
                WorktreeStatus::Ready {
                    head, divergence, ..
                } => serde_json::to_string(&(head, divergence, &w.detached_at)),
                WorktreeStatus::Unavailable { .. } => Ok(String::new()),
            };
            (ingest::key(w.path.raw()), signature.unwrap_or_default())
        })
        .collect()
}

/// Least time between two guard reads asked by the window.
const GUARD_MIN_GAP: Duration = Duration::from_secs(2);

/// Events of an exception that arrive during a read or this soon after it are joined in one read.
const GUARD_JOIN: Duration = Duration::from_millis(500);

/// Entries asked of `guard.log`.
const GUARD_LOG_LIMIT: u32 = 50;

/// Wait after the first id that lacks its detail before asking for it.
const DETAIL_DEBOUNCE: Duration = Duration::from_millis(100);

/// Most pages and bytes of answers one cursor walk takes.
const WALK_MAX_PAGES: usize = 20;
const WALK_MAX_BYTES: usize = 2 * 1024 * 1024;

impl Ctx {
    fn send(&mut self, msg: EngineMessage) {
        match &msg {
            EngineMessage::Discovered {
                candidates,
                replace,
            } => {
                if *replace {
                    self.discovered.clear();
                }
                self.discovered.extend(candidates.iter().cloned());
            }
            EngineMessage::EngineOnly { .. } => self.last_engine_only = Some(msg.clone()),
            EngineMessage::Session { .. } => {
                self.last_engine_only = None;
                self.discovered.clear();
                self.discovered_raw.clear();
                self.last_session = Some(msg.clone());
            }
            _ => {}
        }
        self.sink.send(msg);
    }

    /// Tells the connection state, unless it is the one the listener already has.
    fn show(&mut self, state: ConnState) {
        let msg = EngineMessage::Conn {
            state,
            stale_since_ms: self.stale,
            resync: self.resync,
        };
        if self.last_conn.as_ref() == Some(&msg) {
            return;
        }
        self.last_conn = Some(msg.clone());
        self.sink.send(msg);
    }

    /// An incompatibility that repeats the last one without its path keeps that path.
    fn remember_incompat(&mut self, mut inc: Incompatibility) -> Incompatibility {
        if let Some(prev) = &self.last_incompat
            && inc.daemon_path.is_none()
            && prev.which == inc.which
            && prev.daemon_version == inc.daemon_version
        {
            inc.daemon_path.clone_from(&prev.daemon_path);
        }
        self.last_incompat = Some(inc.clone());
        inc
    }

    fn go_live(&mut self) {
        self.stale = None;
        self.resync = None;
        self.live_wall = Some(wall_ms());
        self.show(ConnState::Live);
    }

    /// The link is gone: whatever was shown may be old since the last `live`.
    fn lost(&mut self) {
        if let Some(since) = self.live_wall.take() {
            self.stale = Some(since);
        }
    }

    /// A new listener (the webview reloaded): it gets what it missed.
    fn on_watch(&mut self, sink: Sink) {
        self.sink = sink;
        for msg in [
            self.last_session.clone(),
            self.last_conn.clone(),
            self.last_engine_only.clone(),
        ]
        .into_iter()
        .flatten()
        {
            self.sink.send(msg);
        }
    }

    /// Sends the discovered repos with a fresh `candidateId` each, keeping their raw paths here.
    fn send_discovered(&mut self, views: &[CandidateView], replace: bool) {
        if replace {
            self.discovered_raw.clear();
        }
        let mut candidates = Vec::with_capacity(views.len());
        for view in views {
            let id = add_target::next_id('c');
            self.discovered_raw.push((id.clone(), view.path.clone()));
            candidates.push(ingest::candidate(view, id));
        }
        self.send(EngineMessage::Discovered {
            candidates,
            replace,
        });
    }

    /// The session ended (or never began): nothing of it survives, and no write is admitted
    /// until the next one sets its own mode.
    fn end_session(&mut self) {
        self.write_mode.store(WriteMode::ReadOnly);
        self.target = None;
        self.discovered_raw.clear();
        self.last_add_at = None;
    }

    /// An order for a session that does not exist: it is answered, never deferred.
    fn refuse_outside_session(&mut self, cmd: HubCmd) {
        match cmd {
            HubCmd::Pick { .. } | HubCmd::PickCandidate { .. } | HubCmd::PickCancelled { .. } => {
                self.send(EngineMessage::RepoTargetNone {
                    cause: TargetNoneCause::NoSession,
                });
            }
            HubCmd::RepoAdd { target_id, .. } => {
                self.send(EngineMessage::RepoAddResult {
                    target_id,
                    result: RepoAddResultDto::ReadOnly,
                });
            }
            HubCmd::Watch(_)
            | HubCmd::Retry { .. }
            | HubCmd::Open { .. }
            | HubCmd::GuardBlocks { .. }
            | HubCmd::Shutdown => {}
        }
    }

    fn resend_discovered(&mut self) {
        if !self.discovered.is_empty() {
            let candidates = self.discovered.clone();
            self.sink.send(EngineMessage::Discovered {
                candidates,
                replace: true,
            });
        }
    }
}

fn wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn millis(wait: Duration) -> u64 {
    u64::try_from(wait.as_millis()).unwrap_or(u64::MAX)
}

fn run(
    mut connector: Box<dyn Connector>,
    own_raptor: Option<PathBuf>,
    sink: Sink,
    write_mode: Arc<SharedMode>,
    rx: Receiver<HubCmd>,
) {
    let mut ctx = Ctx {
        sink,
        own_raptor,
        last_conn: None,
        last_session: None,
        last_engine_only: None,
        discovered: Vec::new(),
        live_wall: None,
        stale: None,
        resync: None,
        last_incompat: None,
        open: None,
        global_roots: Vec::new(),
        graph_offered: false,
        write_mode,
        target: None,
        discovered_raw: Vec::new(),
        last_add_at: None,
    };
    let mut attempt: u32 = 0;
    // The engine is started only when the app opens and when the user asks (D5).
    let mut start = true;
    loop {
        if start {
            ctx.show(ConnState::Starting);
        } else if attempt == 0 {
            ctx.show(ConnState::Connecting);
        }
        let ended = match connector.connect(std::mem::take(&mut start)) {
            Ok(mut link) => session(link.as_mut(), &mut ctx, &rx),
            Err(failure) => End::Failed(failure),
        };
        ctx.end_session();
        ctx.lost();
        let failure = match ended {
            End::Shutdown => return,
            End::Retry(starts) => {
                attempt = 0;
                start = starts;
                continue;
            }
            End::Reconnect => {
                attempt = 0;
                None
            }
            End::Streak => None,
            End::Failed(failure) => Some(failure),
        };
        attempt = attempt.saturating_add(1);
        let state = match failure {
            Some(ConnectFailure::Unsupported) => {
                ctx.show(ConnState::Unsupported);
                wait_for_shutdown(&mut ctx, &rx);
                return;
            }
            // An engine that was live and is gone may be restarting (an update, the login
            // autostart): only after a few attempts is it "stopped".
            Some(ConnectFailure::NotRunning)
                if ctx.stale.is_some() && attempt <= LOST_GRACE_ATTEMPTS =>
            {
                ConnState::Reconnecting {
                    attempt,
                    retry_in_ms: millis(backoff(attempt)),
                }
            }
            Some(ConnectFailure::NotRunning) => ConnState::Stopped {
                reason: StoppedReason::NotRunning,
            },
            Some(ConnectFailure::LaunchFailed) => ConnState::Stopped {
                reason: StoppedReason::LaunchFailed,
            },
            Some(ConnectFailure::Incompatible(inc)) => {
                let inc = ctx.remember_incompat(inc);
                incompatible(&inc, ctx.own_raptor.as_deref())
            }
            Some(ConnectFailure::Rejected) => ConnState::Rejected,
            Some(ConnectFailure::Lost) | None => ConnState::Reconnecting {
                attempt,
                retry_in_ms: millis(backoff(attempt)),
            },
        };
        ctx.show(state);
        match wait(&mut ctx, &rx, backoff(attempt)) {
            Wake::Shutdown => return,
            Wake::Retry(starts) => {
                attempt = 0;
                start = starts;
            }
            Wake::Elapsed => {}
        }
    }
}

enum Wake {
    Elapsed,
    Retry(bool),
    Shutdown,
}

/// Waits `delay` for an order that cuts it short.
fn wait(ctx: &mut Ctx, rx: &Receiver<HubCmd>, delay: Duration) -> Wake {
    let deadline = Instant::now() + delay;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(HubCmd::Shutdown) | Err(RecvTimeoutError::Disconnected) => return Wake::Shutdown,
            Ok(HubCmd::Retry { start }) => return Wake::Retry(start),
            Ok(HubCmd::Watch(sink)) => ctx.on_watch(sink),
            Ok(HubCmd::Open { repo_id }) => ctx.open = Some(repo_id),
            Ok(HubCmd::GuardBlocks { .. }) => {}
            Ok(
                cmd @ (HubCmd::Pick { .. }
                | HubCmd::PickCandidate { .. }
                | HubCmd::PickCancelled { .. }
                | HubCmd::RepoAdd { .. }),
            ) => ctx.refuse_outside_session(cmd),
            Err(RecvTimeoutError::Timeout) => return Wake::Elapsed,
        }
    }
}

fn wait_for_shutdown(ctx: &mut Ctx, rx: &Receiver<HubCmd>) {
    while let Ok(cmd) = rx.recv() {
        match cmd {
            HubCmd::Shutdown => return,
            HubCmd::Watch(sink) => ctx.on_watch(sink),
            HubCmd::Open { repo_id } => ctx.open = Some(repo_id),
            HubCmd::Retry { .. } | HubCmd::GuardBlocks { .. } => {}
            cmd @ (HubCmd::Pick { .. }
            | HubCmd::PickCandidate { .. }
            | HubCmd::PickCancelled { .. }
            | HubCmd::RepoAdd { .. }) => ctx.refuse_outside_session(cmd),
        }
    }
}

/// The state of a daemon the app cannot use, with what the user can do about it (D7). Texts
/// from the daemon are sanitized here; the stop command is built from the raw path.
fn incompatible(inc: &Incompatibility, own_raptor: Option<&Path>) -> ConnState {
    let which = match inc.which {
        IncompatibilityKind::DaemonOlder => IncompatibleWhich::DaemonOlder,
        IncompatibilityKind::AppOlder => IncompatibleWhich::AppOlder,
        IncompatibilityKind::MissingCapabilities => IncompatibleWhich::MissingCapabilities,
    };
    let stop_command = inc.daemon_path.as_deref().and_then(stop_command);
    let own = is_own_engine(inc.daemon_path.as_deref(), own_raptor);
    let action = if own && which != IncompatibleWhich::AppOlder {
        IncompatibleAction::Start
    } else if which == IncompatibleWhich::AppOlder {
        IncompatibleAction::UpdateApp
    } else if stop_command.is_some() {
        IncompatibleAction::CopyStop
    } else {
        IncompatibleAction::None
    };
    ConnState::Incompatible {
        which,
        daemon_version: inc
            .daemon_version
            .as_deref()
            .map(|v| visible(v, NAME_MAX_CHARS)),
        daemon_path: inc
            .daemon_path
            .as_deref()
            .map(|p| visible(p, TEXT_MAX_CHARS)),
        stop_command: stop_command.filter(|_| action != IncompatibleAction::Start),
        action,
    }
}

/// Whether the daemon runs the app's own `raptor`. Fails closed: a path that cannot be resolved
/// is not the app's own.
fn is_own_engine(daemon_path: Option<&str>, own_raptor: Option<&Path>) -> bool {
    let (Some(daemon), Some(own)) = (daemon_path, own_raptor) else {
        return false;
    };
    match (std::fs::canonicalize(daemon), std::fs::canonicalize(own)) {
        (Ok(daemon), Ok(own)) => daemon == own,
        _ => false,
    }
}

fn resync_reason(reason: ApiResync) -> ResyncReason {
    match reason {
        ApiResync::SlowConsumer => ResyncReason::SlowConsumer,
        ApiResync::ReplayUnavailable => ResyncReason::ReplayUnavailable,
        ApiResync::DaemonRestarted => ResyncReason::DaemonRestarted,
        ApiResync::ScopeClosed => ResyncReason::ScopeClosed,
    }
}

/// One connection: what the daemon says, a snapshot, and the stream until the link drops.
fn session(link: &mut dyn Link, ctx: &mut Ctx, rx: &Receiver<HubCmd>) -> End {
    let hello = link.hello().clone();
    let known = hello.capabilities.clone().unwrap_or_default();
    let has = |name: &str| known.iter().any(|c| c == name);
    let missing: Vec<String> = REQUIRED_CAPABILITIES
        .iter()
        .filter(|name| !has(name))
        .map(|name| (*name).to_owned())
        .collect();
    if !missing.is_empty() {
        return End::Failed(ConnectFailure::Incompatible(Incompatibility {
            which: IncompatibilityKind::MissingCapabilities,
            daemon_version: Some(hello.binary_version),
            daemon_path: None,
            missing,
        }));
    }
    let restricted = write_gate::restricted(&hello);
    let mode = write_gate::mode_for(&hello, link.accepted());
    ctx.write_mode.store(mode);
    ctx.graph_offered = hello.methods.iter().any(|m| m == methods::GRAPH_LANES);
    ctx.send(EngineMessage::Session {
        daemon_version: visible(&hello.binary_version, NAME_MAX_CHARS),
        protocol: hello.protocol,
        restricted,
        activity: has(CAP_SCOPE_ACTIVITY.name),
        discovery: has(CAP_DISCOVERY_EVENTS.name),
        mode,
    });
    ctx.show(ConnState::Syncing);
    let mut track = SeqTrack::default();
    let mut repo = RepoScope::default();
    if restricted {
        if restricted_snapshot(link, ctx, hello.profile).is_err() {
            return End::Reconnect;
        }
    } else {
        if sync_global(link, ctx, &mut track, true).is_err() {
            return End::Reconnect;
        }
        if has(CAP_DISCOVERY_EVENTS.name) {
            match link.call(methods::DISCOVERY_CANDIDATES, json!({})) {
                Ok(value) => {
                    if let Ok(result) = serde_json::from_value::<CandidatesResult>(value) {
                        ctx.send_discovered(&result.candidates, true);
                    }
                }
                Err(LinkError::Refused { .. }) => {}
                Err(LinkError::Lost) => return End::Reconnect,
            }
        }
    }
    ctx.go_live();
    if !restricted && open_repo(link, ctx, &mut repo).is_err() {
        return End::Reconnect;
    }
    stream(link, ctx, rx, &mut track, &mut repo, restricted)
}

/// The engine state alone, for a window that must not see repos.
fn restricted_snapshot(
    link: &mut dyn Link,
    ctx: &mut Ctx,
    profile: ConnectionProfile,
) -> Result<(), LinkError> {
    let value = link.call(methods::ENGINE_SNAPSHOT, json!({}))?;
    let engine = match profile {
        ConnectionProfile::Mcp => serde_json::from_value::<McpSnapshot>(value)
            .map(|s| ingest::engine_state(s.engine_state, None)),
        ConnectionProfile::Full => {
            serde_json::from_value::<Snapshot>(value).map(|s| ingest::engine(&s.engine))
        }
    }
    .map_err(|_| LinkError::Lost)?;
    ctx.send(EngineMessage::EngineOnly { engine });
    Ok(())
}

/// A snapshot of the global scope and, when `subscribe`, a subscription from the next sequence
/// of the same daemon run.
fn sync_global(
    link: &mut dyn Link,
    ctx: &mut Ctx,
    track: &mut SeqTrack,
    subscribe: bool,
) -> Result<(), LinkError> {
    let params = to_value(&ScopeSnapshotParams {
        scope: Scope::Global,
    })?;
    let value = link.call(methods::SCOPE_SNAPSHOT, params)?;
    let Ok(ScopeSnapshot::Global(snapshot)) = serde_json::from_value::<ScopeSnapshot>(value) else {
        return Err(LinkError::Lost);
    };
    ctx.global_roots = snapshot
        .repos
        .iter()
        .map(|repo| PathBuf::from(repo.path.raw()))
        .collect();
    ctx.send(EngineMessage::Global(ingest::global(&snapshot)));
    track.reset(&snapshot.run_id, snapshot.scope_seq);
    if subscribe {
        let params = to_value(&ScopeSubscribeParams {
            scope: Scope::Global,
            from_seq: Some(snapshot.scope_seq + 1),
            run_id: Some(snapshot.run_id),
        })?;
        link.call(methods::SCOPE_SUBSCRIBE, params)?;
    }
    Ok(())
}

fn to_value<T: serde::Serialize>(params: &T) -> Result<Value, LinkError> {
    serde_json::to_value(params).map_err(|_| LinkError::Lost)
}

/// Reads the link in slices, attending the orders between them, until it ends.
fn stream(
    link: &mut dyn Link,
    ctx: &mut Ctx,
    rx: &Receiver<HubCmd>,
    track: &mut SeqTrack,
    repo: &mut RepoScope,
    restricted: bool,
) -> End {
    loop {
        loop {
            match rx.try_recv() {
                Ok(cmd) if cmd.is_write() => {
                    if let Some(end) = dispatch_write(link, ctx, cmd) {
                        return end;
                    }
                }
                Ok(HubCmd::Shutdown) | Err(TryRecvError::Disconnected) => return End::Shutdown,
                Ok(HubCmd::Retry { start }) => return End::Retry(start),
                Ok(HubCmd::Watch(sink)) => {
                    ctx.on_watch(sink);
                    if !restricted {
                        if sync_global(link, ctx, track, false).is_err() {
                            return End::Reconnect;
                        }
                        ctx.resend_discovered();
                    }
                }
                Ok(HubCmd::Open { repo_id }) => {
                    ctx.open = Some(repo_id);
                    if !restricted && open_repo(link, ctx, repo).is_err() {
                        return End::Reconnect;
                    }
                }
                Ok(HubCmd::GuardBlocks { repo_id }) => {
                    if !restricted && let Some(end) = guard_blocks(link, ctx, repo, &repo_id) {
                        return end;
                    }
                }
                Ok(HubCmd::Pick { path }) => {
                    if !restricted && let Some(end) = pick_path(link, ctx, repo, path) {
                        return end;
                    }
                }
                Ok(HubCmd::PickCandidate { candidate_id }) => {
                    if !restricted && let Some(end) = pick_candidate(link, ctx, repo, &candidate_id)
                    {
                        return end;
                    }
                }
                Ok(HubCmd::PickCancelled { cause }) => {
                    if !restricted {
                        ctx.send(EngineMessage::RepoTargetNone { cause });
                    }
                }
                // Never reached: the arm of `is_write` above takes it.
                Ok(HubCmd::RepoAdd { .. }) => {}
                Err(TryRecvError::Empty) => break,
            }
        }
        let idle = match link.next(READ_SLICE) {
            Ok(None) => true,
            Ok(Some((recv_ns, notification))) => {
                if !restricted
                    && let Some(end) = apply(link, ctx, (track, repo), recv_ns, &notification)
                {
                    return end;
                }
                false
            }
            Err(_) => return End::Reconnect,
        };
        if !restricted
            && repo
                .guard_reread_after
                .is_some_and(|due| Instant::now() >= due)
            && let Some(end) = read_guard(link, ctx, repo)
        {
            return end;
        }
        if repo.pending_since.is_none() && repo.tracker.has_work() {
            repo.pending_since = Some(Instant::now());
        }
        let due = repo
            .pending_since
            .is_some_and(|since| idle || since.elapsed() >= DETAIL_DEBOUNCE);
        if due && let Some(end) = fetch_prediction(link, ctx, (track, repo)) {
            return end;
        }
        if !restricted && let Some(end) = pump_graph(link, ctx, repo) {
            return end;
        }
    }
}

/// Asks the engine for what the pairs still lack: the rest of a truncated snapshot first, then
/// the detail of the conflict and overlap pairs. `Some` when the link is lost.
fn fetch_prediction(
    link: &mut dyn Link,
    ctx: &mut Ctx,
    (track, repo): (&mut SeqTrack, &mut RepoScope),
) -> Option<End> {
    repo.pending_since = None;
    let repo_id = ctx.open.clone()?;
    if repo.tracker.needs_fill() {
        let generation = repo.generation;
        if let Some(end) = fill_prediction(link, ctx, (track, repo), &repo_id) {
            return Some(end);
        }
        if repo.generation != generation {
            return None;
        }
    }
    loop {
        let ids = repo.tracker.wanted();
        if ids.is_empty() {
            return None;
        }
        repo.tracker.asked(&ids);
        let params = ListPredictionParams {
            repo_id: repo_id.clone(),
            pair_ids: Some(ids),
            ..ListPredictionParams::default()
        };
        match list_prediction(link, &params) {
            Ok((page, _)) => deliver_details(ctx, repo, &repo_id, &page.pairs, false),
            // The pairs stay without detail until their `rev` moves.
            Err(LinkError::Refused { .. }) => {}
            Err(LinkError::Lost) => return Some(End::Reconnect),
        }
    }
}

/// One `prediction.list` call and the bytes of its answer.
fn list_prediction(
    link: &mut dyn Link,
    params: &ListPredictionParams,
) -> Result<(PredictionPage, usize), LinkError> {
    let value = link.call(methods::PREDICTION_LIST, to_value(params)?)?;
    let size = value.to_string().len();
    serde_json::from_value::<PredictionPage>(value)
        .map(|page| (page, size))
        .map_err(|_| LinkError::Refused {
            code: 0,
            data: None,
        })
}

/// Remembers `details` and sends them to the window; an empty page is sent only when it closes a
/// walk.
fn deliver_details(
    ctx: &mut Ctx,
    repo: &mut RepoScope,
    repo_id: &str,
    details: &[PairDetail],
    filled: bool,
) {
    repo.tracker.adopt(details);
    if !details.is_empty() || filled {
        ctx.send(ingest::pair_details(
            repo_id,
            details,
            filled,
            clock::monotonic_ns(),
        ));
    }
}

/// Walks the cursor of `prediction.list` for the pairs a truncated snapshot left out: at most
/// [`WALK_MAX_PAGES`] pages and [`WALK_MAX_BYTES`] of answers. Only a walk that ends for lack of a
/// next cursor says `filled`. Between pages it attends what the engine sent; if that took the
/// scope again (a resync), the walk stops there and the next one starts from the new snapshot.
fn fill_prediction(
    link: &mut dyn Link,
    ctx: &mut Ctx,
    (track, repo): (&mut SeqTrack, &mut RepoScope),
    repo_id: &str,
) -> Option<End> {
    let generation = repo.generation;
    let mut cursor: Option<String> = None;
    let mut bytes = 0usize;
    for _ in 0..WALK_MAX_PAGES {
        let params = ListPredictionParams {
            repo_id: repo_id.to_owned(),
            cursor: cursor.take(),
            ..ListPredictionParams::default()
        };
        let (page, size) = match list_prediction(link, &params) {
            Ok(answer) => answer,
            Err(LinkError::Refused { .. }) => break,
            Err(LinkError::Lost) => return Some(End::Reconnect),
        };
        bytes = bytes.saturating_add(size);
        let finished = page.next_cursor.is_none();
        deliver_details(ctx, repo, repo_id, &page.pairs, finished);
        if finished || bytes >= WALK_MAX_BYTES {
            break;
        }
        cursor = page.next_cursor;
        match link.next(Duration::from_millis(1)) {
            Ok(None) => {}
            Ok(Some((recv_ns, notification))) => {
                if let Some(end) = apply(link, ctx, (track, repo), recv_ns, &notification) {
                    return Some(end);
                }
                if repo.generation != generation || ctx.open.as_deref() != Some(repo_id) {
                    return None;
                }
            }
            Err(_) => return Some(End::Reconnect),
        }
    }
    repo.tracker.walk_done();
    None
}

/// Applies one notification of the stream; `Some` when the session must end.
fn apply(
    link: &mut dyn Link,
    ctx: &mut Ctx,
    (track, repo): (&mut SeqTrack, &mut RepoScope),
    recv_ns: u64,
    notification: &Notification,
) -> Option<End> {
    match notification.method.as_str() {
        methods::NOTIFY_SCOPE_EVENT => {
            let event =
                serde_json::from_value::<ScopeEventNotification>(notification.params.clone())
                    .ok()?;
            match &event.scope {
                Scope::Global => apply_global_event(link, ctx, (track, repo), &event),
                Scope::Repo { repo_id } if ctx.open.as_deref() == Some(repo_id) => {
                    apply_repo_event(link, ctx, repo, recv_ns, &event)
                }
                Scope::Repo { .. } => None,
            }
        }
        methods::NOTIFY_SCOPE_RESYNC => {
            let note =
                serde_json::from_value::<ScopeResyncNotification>(notification.params.clone())
                    .ok()?;
            match &note.scope {
                Scope::Global => {
                    ctx.resync = Some(resync_reason(note.reason));
                    resync(link, ctx, track, true)
                }
                Scope::Repo { repo_id } if ctx.open.as_deref() == Some(repo_id) => {
                    if note.reason == ApiResync::ScopeClosed {
                        close_repo(link, ctx, repo);
                        None
                    } else {
                        reopen(link, ctx, repo)
                    }
                }
                Scope::Repo { .. } => None,
            }
        }
        methods::NOTIFY_RESYNC => {
            if let Ok(note) =
                serde_json::from_value::<ResyncNotification>(notification.params.clone())
            {
                ctx.resync = Some(resync_reason(note.reason));
            }
            // The engine is about to close this connection: the wait must keep growing.
            Some(End::Streak)
        }
        _ => None,
    }
}

/// What `repo.locate` said about a path.
enum Located {
    Observed(String),
    NotObserved,
    Invalid,
}

fn locate(link: &mut dyn Link, path: &str) -> Result<Located, LinkError> {
    match link.call(methods::REPO_LOCATE, json!({ "path": path })) {
        Ok(value) => serde_json::from_value::<RepoLocateResult>(value)
            .map(|found| Located::Observed(visible(&found.repo_id, NAME_MAX_CHARS)))
            .map_err(|_| LinkError::Lost),
        Err(LinkError::Refused { code, .. }) if code == code::INVALID_PARAMS => {
            Ok(Located::Invalid)
        }
        Err(LinkError::Refused { .. }) => Ok(Located::NotObserved),
        Err(LinkError::Lost) => Err(LinkError::Lost),
    }
}

/// Tells the webview the target, with the mode of this connection and the command to paste.
fn send_target(link: &dyn Link, ctx: &mut Ctx, repo: &RepoScope, target: &AddTarget) {
    let watched: Vec<&Path> = ctx
        .global_roots
        .iter()
        .chain(&repo.roots)
        .map(PathBuf::as_path)
        .collect();
    let raptor = shell_command::raptor_path(link.daemon_exe(), ctx.own_raptor.as_deref(), &watched);
    let command = add_target::command(raptor.as_deref(), &target.raw_path);
    let mode = write_gate::mode_for(link.hello(), link.accepted());
    let dto = target.dto(mode, command);
    ctx.send(EngineMessage::RepoTarget { target: dto });
}

/// Makes `raw` the target (replacing any earlier one) and tells whether the engine watches it.
fn pick_path(link: &mut dyn Link, ctx: &mut Ctx, repo: &RepoScope, raw: String) -> Option<End> {
    let state = if Path::new(&raw).is_absolute() {
        match locate(link, &raw) {
            Ok(Located::Observed(repo_id)) => TargetState::Observed { repo_id },
            Ok(Located::NotObserved) => TargetState::NotObserved,
            Ok(Located::Invalid) => TargetState::Invalid,
            Err(_) => return Some(End::Reconnect),
        }
    } else {
        TargetState::Invalid
    };
    let target = AddTarget {
        id: add_target::next_id('t'),
        raw_path: raw,
        adding: false,
        state,
    };
    send_target(link, ctx, repo, &target);
    ctx.target = Some(target);
    None
}

/// Resolves a `candidateId` to the raw path the backend kept for it.
fn pick_candidate(
    link: &mut dyn Link,
    ctx: &mut Ctx,
    repo: &RepoScope,
    candidate_id: &str,
) -> Option<End> {
    let raw = ctx
        .discovered_raw
        .iter()
        .find(|(id, _)| id == candidate_id)
        .map(|(_, path)| path.clone());
    match raw {
        Some(raw) => pick_path(link, ctx, repo, raw),
        None => {
            ctx.send(EngineMessage::RepoTargetNone {
                cause: TargetNoneCause::UnknownCandidate,
            });
            None
        }
    }
}

/// A repo became observed (by this window or by a terminal): if the target waits for that, say so.
fn relocate_target(link: &mut dyn Link, ctx: &mut Ctx, repo: &RepoScope) -> Option<End> {
    let waiting = ctx
        .target
        .as_ref()
        .filter(|t| t.state == TargetState::NotObserved)?;
    let raw = waiting.raw_path.clone();
    match locate(link, &raw) {
        Ok(Located::Observed(repo_id)) => {
            let target = ctx.target.as_mut()?;
            target.state = TargetState::Observed { repo_id };
            let target = target.clone();
            send_target(link, ctx, repo, &target);
            None
        }
        Ok(Located::NotObserved | Located::Invalid) => None,
        Err(_) => Some(End::Reconnect),
    }
}

/// Every write order passes here: the mode is worked out again from this connection, so an order
/// queued with the mode of another one cannot write.
fn dispatch_write(link: &mut dyn Link, ctx: &mut Ctx, cmd: HubCmd) -> Option<End> {
    let (target_id, token) = match cmd {
        HubCmd::RepoAdd { target_id, token } => (target_id, token),
        // Exhaustive on purpose: a new write order does not compile until it gets its arm here.
        HubCmd::Watch(_)
        | HubCmd::Retry { .. }
        | HubCmd::Open { .. }
        | HubCmd::GuardBlocks { .. }
        | HubCmd::Shutdown
        | HubCmd::Pick { .. }
        | HubCmd::PickCandidate { .. }
        | HubCmd::PickCancelled { .. } => return None,
    };
    let result = match write_gate::mode_for(link.hello(), link.accepted()) {
        WriteMode::OsFactor => return write_repo_add(link, ctx, target_id, token),
        WriteMode::ReadOnly => RepoAddResultDto::ReadOnly,
        WriteMode::CopyOnly => RepoAddResultDto::PresenceUnavailable,
    };
    ctx.send(EngineMessage::RepoAddResult { target_id, result });
    None
}

/// The only function that passes a reserved daemon method to the link. The token is spent on entry: it is moved in and dropped.
fn write_repo_add(
    link: &mut dyn Link,
    ctx: &mut Ctx,
    target_id: String,
    _token: write_gate::WriteToken,
) -> Option<End> {
    let now = Instant::now();
    let recent = ctx
        .last_add_at
        .is_some_and(|last| now.duration_since(last) < ADD_MIN_GAP);
    let usable = ctx
        .target
        .as_mut()
        .filter(|t| t.id == target_id && !t.adding && !matches!(t.state, TargetState::Invalid));
    let result = match usable {
        Some(target) if !recent => {
            target.adding = true;
            ctx.last_add_at = Some(now);
            let path = target.raw_path.clone();
            match link.call(methods::REPO_ADD, json!({ "path": path })) {
                Err(LinkError::Lost) => return Some(End::Reconnect),
                reply => add_result(reply),
            }
        }
        _ => RepoAddResultDto::Expired,
    };
    ctx.send(EngineMessage::RepoAddResult { target_id, result });
    None
}

/// What the daemon answered to the add, in the words of the window. A refusal is never a success,
/// and an answer this does not know is a failure, never "needs the terminal".
fn add_result(reply: Result<Value, LinkError>) -> RepoAddResultDto {
    match reply {
        Ok(value) => match serde_json::from_value::<RepoAddResult>(value) {
            Ok(done) => RepoAddResultDto::Added {
                repo_id: visible(&done.repo.repo_id, NAME_MAX_CHARS),
                outcome: match done.outcome {
                    RepoAddOutcome::New => AddOutcome::New,
                    RepoAddOutcome::AlreadyObserved => AddOutcome::AlreadyObserved,
                    RepoAddOutcome::Reactivated => AddOutcome::Reactivated,
                },
            },
            Err(_) => RepoAddResultDto::Failed,
        },
        Err(LinkError::Refused { code, data }) => {
            let reason = data
                .as_ref()
                .and_then(|d| d.get("reason"))
                .and_then(Value::as_str);
            match code {
                code::REPO_REJECTED => RepoAddResultDto::Rejected {
                    reason: match reason {
                        Some("not-a-repo") => AddRejection::NotARepo,
                        Some("untrusted") => AddRejection::Untrusted,
                        _ => AddRejection::Unreadable,
                    },
                },
                code::RESERVED_REFUSED => match reason {
                    Some("no-controlling-terminal" | "unsupported") => {
                        RepoAddResultDto::PresenceUnavailable
                    }
                    _ => RepoAddResultDto::Refused,
                },
                code::INVALID_PARAMS => RepoAddResultDto::Rejected {
                    reason: AddRejection::NotARepo,
                },
                _ => RepoAddResultDto::Failed,
            }
        }
        Err(LinkError::Lost) => RepoAddResultDto::Failed,
    }
}

fn apply_global_event(
    link: &mut dyn Link,
    ctx: &mut Ctx,
    (track, repo): (&mut SeqTrack, &mut RepoScope),
    event: &ScopeEventNotification,
) -> Option<End> {
    match track.accept(event.scope_seq) {
        Verdict::Apply => {
            if event.event.kind == event::REPO_DISCOVERED {
                if let Ok(data) = serde_json::from_value::<
                    gitraptor_api::discovery::RepoDiscoveredData,
                >(event.event.data.clone())
                {
                    ctx.send_discovered(&data.candidates, false);
                }
            } else {
                for msg in ingest::global_event(&event.event) {
                    ctx.send(msg);
                }
            }
            if event.event.kind == event::REPO_OBSERVATION
                && event.event.data.get("observed").and_then(Value::as_bool) == Some(true)
                && let Some(end) = relocate_target(link, ctx, repo)
            {
                return Some(end);
            }
            if is_exception_audit(ctx, &event.event) {
                return exception_changed(link, ctx, repo);
            }
            None
        }
        Verdict::Duplicate | Verdict::Drop => None,
        Verdict::Gap => resync(link, ctx, track, false),
    }
}

/// Whether `event` is a `reserved.audit` of a conscious exception in the open repo. Nothing else
/// of it reaches the window.
fn is_exception_audit(ctx: &Ctx, event: &gitraptor_api::event::Event) -> bool {
    event.kind == RESERVED_AUDIT
        && event
            .data
            .get("operation")
            .and_then(Value::as_str)
            .is_some_and(|op| op.starts_with("guard.exception"))
        && ctx.open.is_some()
        && event.data.get("repo_id").and_then(Value::as_str) == ctx.open.as_deref()
}

/// An exception of the open repo moved: read the log again, joining a burst into one read. The
/// daemon also publishes the refused attempts, so an agent in a loop must not drive the reads.
fn exception_changed(link: &mut dyn Link, ctx: &mut Ctx, repo: &mut RepoScope) -> Option<End> {
    repo.raw_path.as_ref()?;
    let recent = repo
        .last_guard_read
        .filter(|ended| ended.elapsed() < GUARD_JOIN);
    match recent {
        Some(ended) => {
            repo.guard_reread_after.get_or_insert(ended + GUARD_JOIN);
            None
        }
        None => read_guard(link, ctx, repo),
    }
}

/// `guard_blocks` of the window: the open repo's `guard.status` and `guard.log`.
fn guard_blocks(
    link: &mut dyn Link,
    ctx: &mut Ctx,
    repo: &mut RepoScope,
    repo_id: &str,
) -> Option<End> {
    if ctx.open.as_deref() != Some(repo_id) || repo.raw_path.is_none() {
        ctx.send(EngineMessage::GuardBlocksUnavailable {
            repo_id: visible(repo_id, NAME_MAX_CHARS),
            cause: GuardUnavailableCause::NotOpen,
            protection: None,
        });
        return None;
    }
    if repo
        .last_guard_read
        .is_some_and(|ended| ended.elapsed() < GUARD_MIN_GAP)
    {
        return None;
    }
    read_guard(link, ctx, repo)
}

/// Reads `guard.status` then `guard.log` of the open repo and tells the window; `Some` when the
/// link is lost. Reads only: no method of the guard family that writes is ever called.
fn read_guard(link: &mut dyn Link, ctx: &mut Ctx, repo: &mut RepoScope) -> Option<End> {
    let (Some(repo_id), Some(path)) = (ctx.open.clone(), repo.raw_path.clone()) else {
        return None;
    };
    let status = match link.call(
        methods::GUARD_STATUS,
        to_value(&GuardRepoParams { path: path.clone() }).ok()?,
    ) {
        Ok(value) => serde_json::from_value::<GuardStatus>(value).ok(),
        Err(LinkError::Refused { .. }) => None,
        Err(LinkError::Lost) => return Some(End::Reconnect),
    };
    let params = GuardLogParams {
        path: path.clone(),
        since_ms: None,
        limit: Some(GUARD_LOG_LIMIT),
        layer: None,
    };
    let log = match link.call(methods::GUARD_LOG, to_value(&params).ok()?) {
        Ok(value) => serde_json::from_value::<GuardLogResult>(value)
            .map_err(|_| GuardUnavailableCause::LogUnavailable),
        Err(LinkError::Refused { code, .. }) => Err(match code {
            gitraptor_api::rpc::code::INTERNAL => GuardUnavailableCause::LogUnavailable,
            gitraptor_api::rpc::code::REPO_REJECTED => GuardUnavailableCause::NotObserved,
            _ => GuardUnavailableCause::Refused,
        }),
        Err(LinkError::Lost) => return Some(End::Reconnect),
    };
    repo.last_guard_read = Some(Instant::now());
    repo.guard_reread_after = None;
    // A list without the protection state would claim a state it does not know: fail closed.
    let msg = match (log, &status) {
        (Ok(log), Some(status)) => {
            let mut blocks =
                ingest::guard_blocks(&repo_id, Some(status), &log, repo.raptor.as_deref());
            if let Some(pending) = blocks.pending.as_mut()
                && pending.cancel_command.is_none()
            {
                pending.cancel_command = exception_command::cancel(repo.raptor.as_deref(), &path);
            }
            EngineMessage::GuardBlocks { blocks }
        }
        (log, status) => EngineMessage::GuardBlocksUnavailable {
            repo_id: visible(&repo_id, NAME_MAX_CHARS),
            cause: log.err().unwrap_or(GuardUnavailableCause::LogUnavailable),
            protection: status.as_ref().map(ingest::protection),
        },
    };
    ctx.send(msg);
    None
}

/// An event of the open repo: the kinds the fleet shows go to the window, the rest only advance
/// the sequence.
fn apply_repo_event(
    link: &mut dyn Link,
    ctx: &mut Ctx,
    repo: &mut RepoScope,
    recv_ns: u64,
    event: &ScopeEventNotification,
) -> Option<End> {
    match repo.track.accept(event.scope_seq) {
        Verdict::Apply => {
            if event.event.kind == methods::PREDICTION_CHANGED
                && let Ok(changed) =
                    serde_json::from_value::<PredictionChanged>(event.event.data.clone())
            {
                repo.tracker.apply(&changed);
            }
            if ingest::graph_trigger(&event.event) {
                repo.graph.stale = true;
            }
            if event.event.kind == event::WORKTREE_STATE
                && let Ok(data) =
                    serde_json::from_value::<WorktreeStateData>(event.event.data.clone())
                && repo.graph.heads_changed(&data.worktrees)
            {
                repo.graph.stale = true;
            }
            if let Some(msg) = ingest::repo_event(&event.event, recv_ns) {
                ctx.send(msg);
            }
            None
        }
        Verdict::Duplicate | Verdict::Drop => None,
        Verdict::Gap => reopen(link, ctx, repo),
    }
}

/// Takes the open repo again; `Some` when the link is lost.
fn reopen(link: &mut dyn Link, ctx: &mut Ctx, repo: &mut RepoScope) -> Option<End> {
    open_repo(link, ctx, repo).err().map(|_| End::Reconnect)
}

/// The window no longer follows the repo: tell it and forget it. It cancels no subscription:
/// after a `scope-closed` the engine closed the scope itself, and after a refusal the caller
/// already left it. The graph query in flight is cancelled.
fn close_repo(link: &mut dyn Link, ctx: &mut Ctx, repo: &mut RepoScope) {
    if let Some(repo_id) = ctx.open.take() {
        ctx.send(EngineMessage::RepoClosed {
            repo_id: visible(&repo_id, NAME_MAX_CHARS),
        });
    }
    *repo = RepoScope {
        generation: repo.generation.wrapping_add(1),
        graph: std::mem::take(&mut repo.graph).abandon(link),
        ..RepoScope::default()
    };
}

/// Follows the open repo on this connection: leaves the previous subscription, takes a snapshot,
/// subscribes from the next sequence and lists the sessions. A repo the engine refuses is
/// closed; only a lost link is an error.
fn open_repo(link: &mut dyn Link, ctx: &mut Ctx, repo: &mut RepoScope) -> Result<(), LinkError> {
    let Some(repo_id) = ctx.open.clone() else {
        return Ok(());
    };
    repo.graph = std::mem::take(&mut repo.graph).abandon(link);
    leave_repo(link, repo)?;
    match take_repo(link, ctx, repo, &repo_id) {
        Ok(()) => {
            repo.graph.stale = true;
            Ok(())
        }
        // The engine may have kept a subscription taken before the refusal: cancel it.
        Err(LinkError::Refused { .. }) => {
            leave_repo(link, repo)?;
            close_repo(link, ctx, repo);
            Ok(())
        }
        other => other,
    }
}

/// Cancels the subscription to the previous scope, if any (a refusal changes nothing).
fn leave_repo(link: &mut dyn Link, repo: &mut RepoScope) -> Result<(), LinkError> {
    repo.track = SeqTrack::Waiting;
    let Some(subscription) = repo.subscription.take() else {
        return Ok(());
    };
    let params = to_value(&UnsubscribeParams { subscription })?;
    match link.call(methods::EVENTS_UNSUBSCRIBE, params) {
        Ok(_) | Err(LinkError::Refused { .. }) => Ok(()),
        Err(LinkError::Lost) => Err(LinkError::Lost),
    }
}

fn take_repo(
    link: &mut dyn Link,
    ctx: &mut Ctx,
    repo: &mut RepoScope,
    repo_id: &str,
) -> Result<(), LinkError> {
    let scope = Scope::Repo {
        repo_id: repo_id.to_owned(),
    };
    let params = to_value(&ScopeSnapshotParams {
        scope: scope.clone(),
    })?;
    let value = link.call(methods::SCOPE_SNAPSHOT, params)?;
    let Ok(ScopeSnapshot::Repo(snapshot)) = serde_json::from_value::<ScopeSnapshot>(value) else {
        return Err(LinkError::Lost);
    };
    repo.roots = std::iter::once(snapshot.repo.path.raw())
        .chain(snapshot.repo.worktrees.iter().map(|w| w.path.raw()))
        .map(PathBuf::from)
        .collect();
    let raptor = {
        let watched: Vec<&Path> = ctx
            .global_roots
            .iter()
            .chain(&repo.roots)
            .map(PathBuf::as_path)
            .collect();
        shell_command::raptor_path(
            link.daemon_exe(),
            launcher::bundled_raptor().as_deref(),
            &watched,
        )
    };
    repo.graph.heads = lane_heads(&snapshot.repo.worktrees);
    repo.raw_path = Some(snapshot.repo.path.raw().to_owned());
    repo.raptor.clone_from(&raptor);
    repo.last_guard_read = None;
    repo.guard_reread_after = None;
    repo.tracker.reset(snapshot.repo.prediction.as_ref());
    repo.generation = repo.generation.wrapping_add(1);
    repo.pending_since = None;
    ctx.send(EngineMessage::Repo {
        fleet: ingest::repo(&snapshot, raptor.as_deref()),
    });
    let params = to_value(&ScopeSubscribeParams {
        scope,
        from_seq: Some(snapshot.scope_seq + 1),
        run_id: Some(snapshot.run_id.clone()),
    })?;
    let value = link.call(methods::SCOPE_SUBSCRIBE, params)?;
    let subscribed =
        serde_json::from_value::<ScopeSubscribeResult>(value).map_err(|_| LinkError::Lost)?;
    repo.subscription = Some(subscribed.subscription);
    repo.track.reset(&snapshot.run_id, snapshot.scope_seq);
    list_sessions(link, ctx, repo_id)
}

fn list_sessions(link: &mut dyn Link, ctx: &mut Ctx, repo_id: &str) -> Result<(), LinkError> {
    let params = to_value(&SessionsListParams {
        repo_id: Some(repo_id.to_owned()),
        include_ended: false,
        limit: None,
    })?;
    let value = link.call(methods::SESSIONS_LIST, params)?;
    let list = serde_json::from_value::<SessionsListResult>(value).map_err(|_| LinkError::Lost)?;
    ctx.send(EngineMessage::Sessions {
        repo_id: visible(repo_id, NAME_MAX_CHARS),
        detection_available: list.detection_available,
        sessions: list.sessions.iter().filter_map(ingest::session).collect(),
    });
    Ok(())
}

/// Asks for the lanes of the open repo when they may have changed, never more than one query at a
/// time and never closer than [`GraphTrack::spacing`], and tells the window what came back; `Some`
/// when the link is lost. A reply is taken only for the request in flight or the cancelled one
/// still awaited: nothing else the link holds is for this repo.
fn pump_graph(link: &mut dyn Link, ctx: &mut Ctx, repo: &mut RepoScope) -> Option<End> {
    let repo_id = ctx.open.clone()?;
    repo.raw_path.as_ref()?;
    let graph = &mut repo.graph;
    if let Some((id, until)) = graph.awaiting
        && (link.reply(id).is_some() || Instant::now() >= until)
    {
        graph.awaiting = None;
    }
    if let Some((id, sent)) = graph.inflight
        && let Some(answer) = link.reply(id)
    {
        graph.inflight = None;
        graph.last_duration = sent.elapsed();
        match answer {
            Ok(value) => {
                let started = clock::monotonic_ns();
                match serde_json::from_value::<GraphLanes>(value) {
                    Ok(lanes) => {
                        let dto = ingest::graph(&lanes);
                        ctx.send(EngineMessage::Graph {
                            repo_id: visible(&repo_id, NAME_MAX_CHARS),
                            graph: dto,
                            perf: ingest::perf(started),
                        });
                    }
                    Err(_) => graph_unavailable(ctx, &repo_id, GraphUnavailableReason::Failed),
                }
            }
            Err(LinkError::Refused { code, .. }) if code == methods::QUERY_BUSY.code => {
                graph.stale = true;
            }
            Err(LinkError::Refused { code, .. }) if code == methods::QUERY_CANCELLED.code => {}
            Err(LinkError::Refused { .. }) => {
                graph_unavailable(ctx, &repo_id, GraphUnavailableReason::Failed);
            }
            Err(LinkError::Lost) => return Some(End::Reconnect),
        }
    }
    if !graph.stale {
        return None;
    }
    if !ctx.graph_offered {
        graph.stale = false;
        if !std::mem::replace(&mut graph.unsupported_told, true) {
            graph_unavailable(ctx, &repo_id, GraphUnavailableReason::Unsupported);
        }
        return None;
    }
    if graph.inflight.is_some()
        || graph.awaiting.is_some()
        || graph
            .last_sent
            .is_some_and(|sent| sent.elapsed() < graph.spacing())
    {
        return None;
    }
    let params = to_value(&GraphParams {
        repo_id: repo_id.clone(),
    })
    .ok()?;
    let now = Instant::now();
    graph.last_sent = Some(now);
    graph.stale = false;
    match link.submit(methods::GRAPH_LANES, params) {
        Ok(id) => graph.inflight = Some((id, now)),
        Err(LinkError::Refused { .. }) => {
            graph_unavailable(ctx, &repo_id, GraphUnavailableReason::Failed);
        }
        Err(LinkError::Lost) => return Some(End::Reconnect),
    }
    None
}

fn graph_unavailable(ctx: &mut Ctx, repo_id: &str, reason: GraphUnavailableReason) {
    ctx.send(EngineMessage::GraphUnavailable {
        repo_id: visible(repo_id, NAME_MAX_CHARS),
        reason,
    });
}

/// Takes the global scope again and goes back to `live`.
///
/// Only `scope.resync` subscribes again: after a gap the subscription is still open.
fn resync(
    link: &mut dyn Link,
    ctx: &mut Ctx,
    track: &mut SeqTrack,
    subscribe: bool,
) -> Option<End> {
    ctx.show(ConnState::Syncing);
    if sync_global(link, ctx, track, subscribe).is_err() {
        return Some(End::Reconnect);
    }
    ctx.go_live();
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_from_250_ms_and_caps_at_5_s() {
        let ms: Vec<u128> = (1..=8).map(|n| backoff(n).as_millis()).collect();
        assert_eq!(ms, [250, 500, 1000, 2000, 4000, 5000, 5000, 5000]);
        assert_eq!(backoff(0).as_millis(), 250);
        assert_eq!(backoff(u32::MAX).as_millis(), 5000);
    }
}
