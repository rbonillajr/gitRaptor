//! One client connection: accept checks, handshake, dispatch and output.

use std::collections::HashMap;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use gitraptor_api::Untrusted;
use gitraptor_api::attribution::{
    AttributionChangeResult, AttributionCorrectParams, AttributionWithdrawParams,
};
use gitraptor_api::capability::{self, AcceptParams, AcceptResult, CAPABILITIES_PROTOCOL};
use gitraptor_api::catalog::{
    self as catalog, CancelParams, CancelResult, Layer, PrepareParams, PrepareResult, RejectedData,
    RunParams,
};
use gitraptor_api::event::RESERVED_AUDIT;
use gitraptor_api::framing::{FrameError, MAX_MESSAGE_BYTES, decode_request, read_frame};
use gitraptor_api::guard::{EvaluateParams, GuardRejectedData, GuardRepoParams};
use gitraptor_api::mcp_view::{MCP_READ_BURST, MCP_READS_PER_MINUTE};
use gitraptor_api::messages::{
    AuditListParams, AuditListResult, AuditOutcome, ClientIdentity, ClientKind, ConnectionProfile,
    DeclaredAgent, EngineStateView, EventsHistoryParams, EventsHistoryResult, Hello, HelloResult,
    IncompatibleData, McpRepoView, McpSnapshot, NoParams, RefusalReason, RefusedData,
    RegistrationRegisterParams, RegistrationRegisterResult, RegistrationRejectedData,
    RegistrationRejection, RegistrationWithdrawParams, RegistrationWithdrawResult, ReplaceParams,
    RepoAddParams, RepoAddResult, RepoRejectedData, RepoRejection, RepoRetireParams,
    RepoRetireResult, Snapshot, StopResult, SubscribeParams, SubscribeResult, UnsubscribeParams,
};
use gitraptor_api::messages::{
    GitEventKind, MAX_HISTORY_PAGE, MAX_SESSIONS_PAGE, SessionsListParams,
};
use gitraptor_api::methods::{self, METHODS, McpUnavailable, McpUnavailableData, MethodSpec};
use gitraptor_api::prediction::{self, ListPredictionParams, PredictionPage};
use gitraptor_api::rpc::{
    ErrorObject, Id, InvalidData, InvalidReason, Request, Response, ScopeRefusal, ScopeRefusedData,
    code,
};
use gitraptor_api::scope::{
    AttentionView, AutostartView, ConnectionRequester, GlobalSnapshot, RepoLocateParams,
    RepoLocateResult, RepoSnapshot, RepoSummaryView, Scope, ScopeSnapshot, ScopeSnapshotParams,
    ScopeSubscribeParams, ScopeSubscribeResult,
};
use gitraptor_api::timemachine::EntryOrigin;
use gitraptor_api::timemachine::{
    ConfirmationToken, Invalid as TmInvalid, KeptPath, MAX_KEPT_PATHS, MAX_OVERLAP_CONFLICTS,
    MAX_REPORTED_PATHS, MAX_REPORTED_REFS, MAX_SINCE_SECS, McpRequesterView, NotRestored,
    NotRestoredReason, NoticesParams, NoticesResult, OperationRunResult, OverlapConflict,
    OverlapSubject, OverlapUndone, PriorFailedData, RedoParams, RedoResult, RequestChannel,
    RequesterView, ResolveParams, RestoreParams, RestoreResult, SnapshotParams, Surface,
    TIMELINE_DEFAULT_LIMIT, TimelineParams, TmConfirmData, TmOverlap, TmRejectReason,
    TmRejectedData, UndoParams, UndoResult, parse_since,
};
use gitraptor_git::{ReaderOptions, RepoReader};

use super::audit_view;
use super::authz::{AcceptedPeer, ChainLink, Verdict, check_reserved};
use super::bus::{Outbox, Subscribed};
use super::desktop::{self, DesktopDecision};
use super::mcp_conflicts;
use super::mcp_status;
use super::peer::{ProcInfo, peer_cred, process_cwd};
use super::requester::{self, Resolution};
use super::requester_profile;
use super::transport::Stream;
use super::validate;
use super::{ServerCtx, file_id};
use crate::daemon::{
    AttributionError, CHANGE_LIST_BUDGET, CorrectRequest, Field, GuardLogReply, GuardReply,
    GuardRequest, RegisterRequest, RegistrationError, RepoAddRequest, RepoCommandError, StopCause,
    WithdrawCorrectionRequest, WithdrawRequest, now_ms,
};
use crate::executor::{
    Caller, ExecError, PrepareInput, RunEnv, RunInput, layer_for, oplog_channel,
};
use crate::profile::{Agent, AgentKind, AuditRow, Author};
use crate::timemachine::apply::ApplyReport;
use crate::timemachine::apply::{ApplyWarning, PathIssue};
use crate::timemachine::confirm::Confirmation;
use crate::timemachine::manual::{self, ManualError, QuotaHit};
use crate::timemachine::oplog::Requester;
use crate::timemachine::oplog::{AbsentStore, SnapshotRefs};
use crate::timemachine::oplog::{OperationFilter, SnapshotFilter};
use crate::timemachine::protected::scope::{
    operation_in, require_attributed, scope_for, snapshot_in,
};
use crate::timemachine::protected::{
    ProtectedError, RepoHandle, ScopeError, StepFailure, failure_text, registered_worktrees,
    worktree_key,
};
use crate::timemachine::restore::{
    CandidateContext, RestoreDone, RestoreError, resolve_point_prefix_with, restore_to,
};
use crate::timemachine::timeline::{
    AgentFilter, EngineSide, FILES_BUDGET, OplogRead, PathsCache, PathsSource, SessionActors,
    TimelineQuery, build_timeline_from, fill_files,
};
mod exception;

use crate::timemachine::overlap::{OverlapReport, Subject as OverlapSubjectCore};
use crate::timemachine::redo::{RedoDone, RedoError, redo_last};
use crate::timemachine::timeline::recorded_actor;
use crate::timemachine::undo::TmRepoHandle;
use crate::timemachine::undo::{
    RawSide, Selection, UndoDone, UndoEnv, UndoError, Undone, tm_scope_for, undo_selected,
};

/// Longest audit page.
const MAX_AUDIT_PAGE: u32 = 500;

/// Reads of the audit to fill one page when rows cannot be read.
const MAX_AUDIT_READS: u32 = 8;

/// Reserved-command attempts per connection: one per second, bursts of
/// this many. Each attempt writes an audit row, so the audit cannot be
/// flooded from one connection.
const RESERVED_BURST: u32 = 5;

/// `daemon.replace` from anything but the installed binary: a reserved stop.
const REPLACE_AS_STOP: MethodSpec = MethodSpec {
    name: methods::DAEMON_REPLACE,
    reserved: true,
    mcp: false,
    implemented_by: None,
    writes: methods::RepoWrite::None,
    since: gitraptor_api::MIN_COMPATIBLE_PROTOCOL,
};

struct ConnEntry {
    id: u64,
    client: (u32, u64),
    stream: Stream,
    outbox: Arc<Outbox>,
    writer: Option<std::thread::JoinHandle<()>>,
}

/// Open connections.
#[derive(Default)]
pub(crate) struct ConnTable {
    next_id: u64,
    entries: Vec<ConnEntry>,
}

/// Checks a freshly accepted socket and, if it passes, serves it on its own
/// thread.
pub(crate) fn accept(ctx: &Arc<ServerCtx>, stream: Stream) {
    // On the clock of the start times it is compared with.
    let accepted_us = super::peer::proc_clock_us();
    let Ok(cred) = peer_cred(&stream) else {
        ctx.logger
            .warn("client_rejected", &[("reason", "peer-unreadable".into())]);
        return;
    };
    if cred.uid != ctx.uid {
        // SEC-01: another user. Closed before reading a single byte.
        ctx.logger
            .warn("client_rejected", &[("reason", "uid".into())]);
        return;
    }
    let info = ctx.procs.read(cred.pid).ok();
    let start_us = info.as_ref().map_or(0, |i| i.start_us);
    let limits = ctx.config.limits;
    let peer = AcceptedPeer {
        pid: cred.pid,
        start_us,
        accepted_us,
    };

    let total = ctx
        .conns
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entries
        .len();
    // Past the general limit only the developer gets in: a client that would
    // pass the reserved checks (a pty alone is not enough, an agent can open
    // one), so a flood of agent connections cannot lock the developer out.
    let developer =
        total >= limits.max_connections && check_reserved(peer, &ctx.checks()).refused.is_none();
    let mut table = ctx.conns.lock().unwrap_or_else(|e| e.into_inner());
    let total = table.entries.len();
    let same_client = table
        .entries
        .iter()
        .filter(|c| c.client == (cred.pid, start_us))
        .count();
    let room = total < limits.max_connections
        || (developer && total < limits.max_connections + limits.terminal_slots);
    if !room || same_client >= limits.per_client {
        drop(table);
        ctx.logger
            .warn("client_rejected", &[("reason", "connection-limit".into())]);
        refuse_connection(&stream, ctx.config.limits.write_timeout);
        return;
    }
    let Ok(reader_stream) = stream.try_clone() else {
        return;
    };
    let outbox = Outbox::new(limits.outbox);
    let writer = spawn_writer(&stream, Arc::clone(&outbox), limits.write_timeout);
    table.next_id += 1;
    let id = table.next_id;
    table.entries.push(ConnEntry {
        id,
        client: (cred.pid, start_us),
        stream,
        outbox: Arc::clone(&outbox),
        writer,
    });
    drop(table);

    let thread_ctx = Arc::clone(ctx);
    // A client waits on every request of the connection, a prior included: UserInitiated.
    let spawned = crate::work_class::spawn_unpooled(
        crate::work_class::WorkClass::UserInitiated,
        "raptor-conn",
        move || {
            let mut conn = Connection {
                ctx: &thread_ctx,
                id,
                peer,
                info,
                outbox: Arc::clone(&outbox),
                profile: ConnectionProfile::Full,
                protocol: thread_ctx.config.protocol,
                capabilities: std::collections::BTreeSet::new(),
                accepted: false,
                phase: Phase::Handshake,
                subscriptions: Vec::new(),
                next_subscription: 1,
                bucket: Bucket::new(
                    thread_ctx.config.limits.rate_per_sec,
                    thread_ctx.config.limits.burst,
                ),
                reserved_bucket: Bucket::new(1, RESERVED_BURST),
                mcp_read_bucket: Bucket::per_minute(MCP_READS_PER_MINUTE, MCP_READ_BURST),
                mcp_write_bucket: std::sync::Mutex::new(Bucket::per_minute(
                    gitraptor_api::mcp_view::MCP_WRITES_PER_MINUTE,
                    gitraptor_api::mcp_view::MCP_WRITE_BURST,
                )),
                mcp_last: std::sync::Mutex::new(None),
                mcp_cursors: std::sync::Mutex::new(super::mcp_status::McpCursors::default()),
                slot: None,
                desktop: None,
                narrowed: false,
                queries: super::query::QueryTable::default(),
                log_cursors: Arc::default(),
            };
            conn.serve(reader_stream);
            // The connection is closing: its queries stop before the pool's one thread is held.
            conn.queries.cancel_all();
            if let Some(wiring) = &thread_ctx.protected {
                wiring.executor.drop_connection(id);
            }
            thread_ctx.bus.drop_outbox(&outbox);
            outbox.close();
            remove(&thread_ctx, id);
        },
    );
    if spawned.is_err() {
        remove(ctx, id);
    }
}

fn refuse_connection(stream: &Stream, timeout: Duration) {
    let _ = stream.set_write_timeout(Some(timeout));
    let error = Response::err(
        None,
        ErrorObject::new(code::LIMIT_REACHED, "too many connections"),
    );
    if let Ok(line) = serde_json::to_string(&error) {
        let mut stream = stream;
        let _ = stream.write_all(line.as_bytes());
        let _ = stream.write_all(b"\n");
    }
}

fn spawn_writer(
    stream: &Stream,
    outbox: Arc<Outbox>,
    timeout: Duration,
) -> Option<std::thread::JoinHandle<()>> {
    let mut stream = stream.try_clone().ok()?;
    let _ = stream.set_write_timeout(Some(timeout));
    std::thread::Builder::new()
        .name("raptor-conn-out".into())
        .spawn(move || {
            while let Some(line) = outbox.next() {
                if stream.write_all(line.as_bytes()).is_err() || stream.write_all(b"\n").is_err() {
                    break;
                }
            }
            outbox.close();
            let _ = stream.shutdown(std::net::Shutdown::Both);
        })
        .ok()
}

fn remove(ctx: &ServerCtx, id: u64) {
    let entry = {
        let mut table = ctx.conns.lock().unwrap_or_else(|e| e.into_inner());
        let pos = table.entries.iter().position(|c| c.id == id);
        pos.map(|p| table.entries.remove(p))
    };
    // A closed connection forgets its challenge: they would pile up otherwise.
    if let Some(tm) = &ctx.time_machine {
        tm.challenges.forget(id);
    }
    if let Some(mut entry) = entry {
        entry.outbox.close();
        if let Some(writer) = entry.writer.take() {
            let _ = writer.join();
        }
    }
}

/// Closes every connection after its queued output is written, waiting at
/// most `grace` for the writers.
pub(crate) fn close_all(ctx: &ServerCtx, grace: Duration) {
    let entries: Vec<ConnEntry> = {
        let mut table = ctx.conns.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut table.entries)
    };
    for entry in &entries {
        entry.outbox.close();
        // Unblocks the reader thread.
        let _ = entry.stream.shutdown(std::net::Shutdown::Read);
    }
    let deadline = Instant::now() + grace;
    for mut entry in entries {
        if let Some(writer) = entry.writer.take() {
            while !writer.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            if writer.is_finished() {
                let _ = writer.join();
            }
        }
        let _ = entry.stream.shutdown(std::net::Shutdown::Both);
    }
}

/// Token bucket (SEC-08).
pub(super) struct Bucket {
    tokens: f64,
    rate: f64,
    burst: f64,
    last: Instant,
}

impl Bucket {
    pub(super) fn new(rate_per_sec: u32, burst: u32) -> Self {
        Self {
            tokens: f64::from(burst),
            rate: f64::from(rate_per_sec),
            burst: f64::from(burst),
            last: Instant::now(),
        }
    }

    pub(super) fn per_minute(rate_per_min: u32, burst: u32) -> Self {
        Self {
            rate: f64::from(rate_per_min) / 60.0,
            ..Self::new(0, burst)
        }
    }

    fn refill(&mut self) {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last).as_secs_f64();
        self.last = now;
        self.tokens = (self.tokens + elapsed * self.rate).min(self.burst);
    }

    pub(super) fn take(&mut self) -> bool {
        self.refill();
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    /// Whether the bucket holds its whole burst again.
    pub(super) fn is_full(&mut self) -> bool {
        self.refill();
        self.tokens >= self.burst
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Handshake,
    /// `hello` failed on the protocol version: only `daemon.replace`.
    Incompatible,
    Ready,
}

struct Connection<'a> {
    ctx: &'a Arc<ServerCtx>,
    /// Id of the connection in the table: plans are bound to it (M-04).
    id: u64,
    peer: AcceptedPeer,
    info: Option<ProcInfo>,
    outbox: Arc<Outbox>,
    profile: ConnectionProfile,
    /// Protocol negotiated in `hello`: the connection sees the methods and
    /// shapes of this version (DS-TS-GRP-004 E-D1).
    protocol: u32,
    /// The shapes the connection understands: those its protocol implies,
    /// and from protocol 9 the ones it accepted (ADR-GRP-016 § 1).
    capabilities: std::collections::BTreeSet<&'static str>,
    /// `connection.accept` was answered: it is taken once.
    accepted: bool,
    phase: Phase,
    subscriptions: Vec<u32>,
    next_subscription: u32,
    bucket: Bucket,
    reserved_bucket: Bucket,
    /// Reads of an `mcp` connection (US-MCP-005, ADR-MCP-001 § 6): its own
    /// budget, so an agent in a loop cannot starve the other connections.
    mcp_read_bucket: Bucket,
    /// Writes of an `mcp` connection (ADR-MCP-001 § 6): spent after the snapshot quota answered,
    /// so a looping agent gets its real wait. A lock only because `prepare` takes `&self`.
    mcp_write_bucket: std::sync::Mutex<Bucket>,
    /// The repo id and root of the last scope `mcp.status` served: where a caller whose worktree
    /// was deleted still is (US-MCP-004). Dies with the connection.
    mcp_last: std::sync::Mutex<Option<(String, PathBuf)>>,
    /// The cursors this connection was given by `mcp.status`: opaque handles into this table,
    /// valid for no other connection.
    mcp_cursors: std::sync::Mutex<super::mcp_status::McpCursors>,
    /// The requester slot claimed when `hello` ended (S-03): `None` for the developer and the
    /// hook client. Its key is the one the connection counts for until it closes.
    slot: Option<super::limits::Slot>,
    /// The profile decision of a desktop-class connection, fixed at `hello`;
    /// `None` for every other connection.
    desktop: Option<DesktopDecision>,
    /// `mcp` by its requester, not by what it declared (S-01, TS-GRP-010 D8):
    /// it keeps its declared channel, its own reserved verdict and the read
    /// budgets of a client that is not MCP. Fixed at `hello`.
    narrowed: bool,
    /// The on-demand queries of this connection that are in flight (N8).
    queries: super::query::QueryTable,
    /// The cursors of `log.page` of this connection (TS-CKP-007).
    log_cursors: Arc<std::sync::Mutex<super::history::cursor::LogCursors>>,
}

/// What a handled request leads to.
enum After {
    Continue,
    Close,
}

impl Connection<'_> {
    fn serve(&mut self, stream: Stream) {
        let limits = self.ctx.config.limits;
        // The whole handshake has one deadline, not one per read.
        let handshake_deadline = Instant::now() + limits.handshake_timeout;
        let mut reader = BufReader::new(stream);
        let mut buf = Vec::new();
        loop {
            if self.ctx.stopping.load(Ordering::SeqCst) || self.outbox.is_lagged() {
                return;
            }
            let timeout = match self.phase {
                Phase::Ready if !self.subscriptions.is_empty() => None,
                // An idle connection without subscriptions is closed.
                Phase::Ready => Some(limits.idle_timeout),
                _ => {
                    let left = handshake_deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return;
                    }
                    Some(left)
                }
            };
            let _ = reader.get_ref().set_read_timeout(timeout);
            match read_frame(&mut reader, &mut buf, MAX_MESSAGE_BYTES) {
                Ok(true) => {}
                Ok(false) | Err(FrameError::Io(_)) => return,
                Err(FrameError::TooLarge) => {
                    self.send(Response::err(
                        None,
                        ErrorObject::new(code::INVALID_REQUEST, "message too large"),
                    ));
                    if self.phase != Phase::Ready {
                        return;
                    }
                    continue;
                }
            }
            let request = match decode_request(&buf) {
                Ok(request) => request,
                Err(error) => {
                    self.send(Response::err(None, error));
                    if self.phase != Phase::Ready {
                        return;
                    }
                    continue;
                }
            };
            let after = match self.phase {
                Phase::Handshake => self.handshake(&request),
                Phase::Incompatible => self.incompatible(&request),
                Phase::Ready => {
                    if self.bucket.take() {
                        self.dispatch(&request)
                    } else {
                        self.send(Response::err(
                            Some(request.id.clone()),
                            ErrorObject::new(code::RATE_LIMITED, "rate limited"),
                        ));
                        After::Continue
                    }
                }
            };
            if matches!(after, After::Close) {
                return;
            }
        }
    }

    fn send(&self, response: Response) {
        self.outbox.push(&response);
    }

    fn reply<T: serde::Serialize>(&self, id: &Id, result: Result<T, ErrorObject>) {
        self.send(match result {
            Ok(value) => Response::ok(id.clone(), value),
            Err(error) => Response::err(Some(id.clone()), error),
        });
    }

    fn handshake(&mut self, request: &Request) -> After {
        if request.method != methods::HELLO {
            self.send(Response::err(
                Some(request.id.clone()),
                ErrorObject::new(code::HANDSHAKE_REQUIRED, "send hello first"),
            ));
            return After::Close;
        }
        let hello: Hello = match request.params() {
            Ok(hello) => hello,
            Err(error) => {
                self.send(Response::err(Some(request.id.clone()), error));
                return After::Close;
            }
        };
        if hello.client_version.len() > gitraptor_api::messages::MAX_CLIENT_VERSION_LEN {
            self.send(Response::err(
                Some(request.id.clone()),
                ErrorObject::new(code::INVALID_PARAMS, "client_version too long"),
            ));
            return After::Close;
        }
        // The peer's executable, not its claim, decides the class; its
        // requester decides the profile (S-01).
        let exe = self.info.as_ref().and_then(|i| i.exe.as_deref());
        let mut narrowed_by = None;
        if self.is_desktop_exe(exe) {
            let checks = self.ctx.checks();
            let identity = desktop::path_identity(
                exe,
                &desktop::system_app_dirs(checks.uid),
                &desktop::SystemFs,
                checks.uid,
            );
            let decision = desktop::decide(
                self.peer,
                &checks,
                Some(&self.ctx.marks),
                hello.client,
                exe,
                identity,
            );
            self.desktop = Some(decision);
            self.profile = decision.profile;
        } else {
            // S-01: the profile follows the requester, whatever the client.
            #[cfg(debug_assertions)]
            let children_as_self = self.ctx.config.test_daemon_children_as_self;
            #[cfg(not(debug_assertions))]
            let children_as_self = false;
            let decision = requester_profile::decide(
                self.peer,
                &self.ctx.checks(),
                Some(&self.ctx.marks),
                hello.client,
                exe,
                self.installed_exe(),
                children_as_self,
            );
            // D3-bis: only in debug builds, under a test's agent matcher.
            #[cfg(debug_assertions)]
            let decision =
                requester_profile::test_ttyless(decision, self.ctx.config.agents.is_override());
            self.profile = decision.profile;
            self.narrowed = decision.narrowed();
            narrowed_by = decision.narrowed().then_some(decision.reason);
        }
        let window = self.ctx.config.min_protocol..=self.ctx.config.protocol;
        if !window.contains(&hello.protocol) {
            self.send(Response::err(
                Some(request.id.clone()),
                ErrorObject::new(code::INCOMPATIBLE_PROTOCOL, "incompatible protocol").with_data(
                    IncompatibleData {
                        daemon_protocol: self.ctx.config.protocol,
                        binary_version: self.ctx.daemon.binary_version.clone(),
                    },
                ),
            ));
            self.phase = Phase::Incompatible;
            return After::Continue;
        }
        self.protocol = hello.protocol;
        self.capabilities = capability::implied(self.protocol)
            .into_iter()
            .filter(|c| self.ctx.config.capabilities.contains(c))
            .collect();
        self.apply_capabilities();
        if let Some(refused) = self.claim_slot(hello.client) {
            self.send(Response::err(Some(request.id.clone()), refused));
            return After::Close;
        }
        if let Some(decision) = self.desktop {
            // Closed vocabulary only: no path, pid nor client text.
            let profile = match decision.profile {
                ConnectionProfile::Full => "full",
                ConnectionProfile::Mcp => "mcp",
            };
            self.ctx.logger.info(
                "desktop_client",
                &[
                    ("class", Field::Text("desktop")),
                    ("identity", Field::Text(decision.identity.as_str())),
                    ("profile", Field::Text(profile)),
                    ("reason", Field::Text(decision.reason.as_str())),
                ],
            );
        }
        if let Some(reason) = narrowed_by {
            // Closed vocabulary only: no path, pid nor client text.
            let class = if hello.client == ClientKind::Cli {
                "cli"
            } else {
                "other"
            };
            self.ctx.logger.info(
                "client_profile",
                &[
                    ("class", Field::Text(class)),
                    ("profile", Field::Text("mcp")),
                    ("reason", Field::Text(reason.as_str())),
                ],
            );
        }
        // N5: who the daemon sees, for the Cockpit's "you act as". Only for
        // `cli` clients of protocol 6 on a full connection, and for the
        // desktop class whatever its profile: the hook client connects often
        // and does not need the process walk.
        let requester = (self.has(methods::CAP_REQUESTER.name)
            && ((hello.client == ClientKind::Cli
                && (self.profile == ConnectionProfile::Full || self.narrowed))
                || self.desktop.is_some()))
        .then(|| self.connection_requester());
        let result = HelloResult {
            protocol: self.protocol,
            binary_version: self.ctx.daemon.binary_version.clone(),
            instance_id: self.ctx.instance_id.clone(),
            daemon_pid: self.ctx.daemon.pid,
            profile: self.profile,
            max_message_bytes: MAX_MESSAGE_BYTES as u64,
            methods: METHODS
                .iter()
                .filter(|m| self.offered(m))
                .map(|m| m.name.to_owned())
                .collect(),
            requester,
            // Protocol 5 to 8 reject unknown fields: only 9 hears of them.
            capabilities: (self.protocol >= CAPABILITIES_PROTOCOL).then(|| {
                self.ctx
                    .config
                    .capabilities
                    .iter()
                    .map(|c| (*c).to_owned())
                    .collect()
            }),
        };
        self.reply(&request.id, Ok(result));
        self.phase = Phase::Ready;
        After::Continue
    }

    /// S-03: the requester slot of this connection, claimed once at the end of `hello` with the
    /// requester `resolve` gives now; the answer that refuses it at the cap.
    fn claim_slot(&mut self, client: ClientKind) -> Option<ErrorObject> {
        let hook_client = super::limits::is_hook_client(
            self.profile,
            client,
            client == ClientKind::Other && self.installed_exe(),
        );
        let resolution = if hook_client {
            None
        } else {
            self.resolve().ok()
        };
        let key = super::limits::key_of(resolution.as_ref(), hook_client, || {
            check_reserved(self.peer, &self.ctx.checks())
                .refused
                .is_none()
        })?;
        match self.ctx.requester_limits.claim(key) {
            Ok(slot) => {
                self.slot = Some(slot);
                None
            }
            Err(super::limits::Full) => {
                self.ctx.logger.warn(
                    "client_rejected",
                    &[("reason", "requester-connections".into())],
                );
                Some(
                    ErrorObject::new(
                        code::LIMIT_REACHED,
                        "too many connections of this requester",
                    )
                    .with_data(serde_json::json!({ "reason": "requester-connections" })),
                )
            }
        }
    }

    /// Whether the peer's executable is the binary the daemon was launched
    /// from (the installed `raptor`).
    fn installed_exe(&self) -> bool {
        let exe = self.info.as_ref().and_then(|i| i.exe.as_deref());
        let launch = &self.ctx.launch;
        exe.and_then(file_id).is_some_and(|caller| {
            launch.file == Some(caller) || file_id(&launch.path) == Some(caller)
        })
    }

    /// Whether the connection understands the shape `capability` names.
    fn has(&self, capability: &str) -> bool {
        self.capabilities.contains(capability)
    }

    /// Declared authorship in Git events (US-GRD-019): only with the
    /// capability, and never for `raptor-mcp`, whose view carries no names
    /// or emails (amendment of ADR-GRP-013), even if it asked for it.
    fn authorship_events(&self) -> bool {
        self.profile == ConnectionProfile::Full && self.has(methods::CAP_EVENTS_AUTHORSHIP.name)
    }

    /// Whether the connection reads the end of an announced action in the audit. Never
    /// `raptor-mcp`: it has no audit.
    fn audit_outcomes(&self) -> bool {
        self.profile == ConnectionProfile::Full && self.has(methods::CAP_AUDIT_OUTCOMES.name)
    }

    /// Whether the connection reads the `changed` outcome of a confirmation of the team
    /// baseline: it needs `guard.team-confirmation` on top of `audit.outcomes`.
    fn team_confirm_outcomes(&self) -> bool {
        self.audit_outcomes() && self.has(methods::CAP_GUARD_TEAM_CONFIRMATION.name)
    }

    /// Whether the connection reads the `used` outcome of a conscious exception: it needs
    /// `guard.exception` on top of `audit.outcomes`.
    fn exception_outcomes(&self) -> bool {
        self.audit_outcomes() && self.has(methods::CAP_GUARD_EXCEPTION.name)
    }

    /// What the connection's capabilities change in what it is sent.
    fn apply_capabilities(&self) {
        // Nor the end of an announced action in `reserved.audit` without `audit.outcomes`.
        self.outbox
            .set_without_audit_outcomes(!self.audit_outcomes());
        self.outbox
            .set_without_changed_outcome(!self.team_confirm_outcomes());
        self.outbox
            .set_without_used_outcome(!self.exception_outcomes());
        // A connection without it cannot read Git events of kind `reset`
        // (protocol 8, US-TMC-004).
        self.outbox
            .set_before_reset(!self.has(methods::CAP_GIT_RESET.name));
        // Nor the last activity and fetch of `worktree.state` without
        // `scope.activity` (DEP-CKP-4).
        self.outbox
            .set_without_activity(!self.has(methods::CAP_SCOPE_ACTIVITY.name));
        // Nor the observation tiers without `observation.tiers` (TS-GRP-006).
        self.outbox
            .set_without_tiers(!self.has(methods::CAP_OBSERVATION_TIERS.name));
        // Nor the operation and unmerged paths without `observation.special-states`.
        self.outbox
            .set_without_special_states(!self.has(methods::CAP_OBSERVATION_SPECIAL_STATES.name));
        // Nor the actor of the uncommitted changes without `observation.change-attribution`.
        self.outbox.set_without_change_attribution(
            !self.has(methods::CAP_OBSERVATION_CHANGE_ATTRIBUTION.name),
        );
        // Nor the origin of each worktree without `observation.worktree-origin`.
        self.outbox
            .set_without_worktree_origin(!self.has(methods::CAP_OBSERVATION_WORKTREE_ORIGIN.name));
        // Nor the cause `worktree-removed` without `sessions.worktree-removed`.
        self.outbox
            .set_without_worktree_removed(!self.has(methods::CAP_SESSIONS_WORKTREE_REMOVED.name));
        // Nor the discovered repos without `discovery.events`, and never to
        // `raptor-mcp` (US-GRP-020, SEC-MCP-01).
        self.outbox.set_without_discovery(
            self.profile != ConnectionProfile::Full
                || !self.has(methods::CAP_DISCOVERY_EVENTS.name),
        );
        // Nor the loss of the protection without `guard.protection` (US-GRD-004).
        // Never to `raptor-mcp` either (BR-AUTH-004).
        self.outbox.set_without_protection(
            self.profile != ConnectionProfile::Full
                || !self.has(methods::CAP_GUARD_PROTECTION.name),
        );
        // Nor the declared authorship of commits without `events.authorship`
        // (US-GRD-019): `raptor-mcp` never asks for it.
        self.outbox
            .set_without_authorship(!self.authorship_events());
        // Nor the predictor's pairs without `prediction.pairs`: the wire does not change.
        self.outbox.set_without_prediction(!self.prediction_pairs());
    }

    /// Whether the connection reads the predictor's pairs in its snapshot and stream. Never
    /// `raptor-mcp`: it reads them through its own projection.
    fn prediction_pairs(&self) -> bool {
        self.profile == ConnectionProfile::Full && self.has(methods::CAP_PREDICTION_PAIRS.name)
    }

    /// `prediction.list`: the published pairs of a repo in detail, by page, with the `rev` of
    /// their summaries. A repo the predictor has not published has none.
    fn prediction_list(
        &self,
        params: &ListPredictionParams,
    ) -> Result<PredictionPage, ErrorObject> {
        prediction::validate_list(params)
            .map_err(|_| ErrorObject::new(code::INVALID_PARAMS, "invalid params"))?;
        let worktree = params.worktree.as_deref().map(Path::new);
        let mut details =
            crate::predict::store::predict_read(&self.ctx.prediction, &params.repo_id, worktree);
        if let Some(ids) = &params.pair_ids {
            details.retain(|d| ids.contains(&d.summary.pair_id));
        }
        Ok(prediction::page(details, params.cursor.as_deref()))
    }

    /// `connection.accept` (protocol 9): the client's capabilities, once and
    /// before its first subscription, so no event it already received
    /// changes shape. Names the daemon does not serve are ignored.
    fn connection_accept(&mut self, params: AcceptParams) -> Result<AcceptResult, ErrorObject> {
        if self.accepted || !self.subscriptions.is_empty() {
            return Err(ErrorObject::new(
                code::INVALID_REQUEST,
                "capabilities are accepted once, before any subscription",
            ));
        }
        if params.capabilities.len() > capability::MAX_ACCEPTED
            || params
                .capabilities
                .iter()
                .any(|c| c.is_empty() || c.len() > capability::MAX_NAME_LEN)
        {
            return Err(ErrorObject::new(
                code::INVALID_PARAMS,
                "invalid capabilities",
            ));
        }
        self.accepted = true;
        let served = &self.ctx.config.capabilities;
        self.capabilities.extend(
            served
                .iter()
                .copied()
                .filter(|c| params.capabilities.iter().any(|asked| asked == c)),
        );
        self.apply_capabilities();
        Ok(AcceptResult {
            capabilities: self.capabilities.iter().map(|c| (*c).to_owned()).collect(),
        })
    }

    fn offered(&self, m: &MethodSpec) -> bool {
        m.name != methods::HELLO
            && (m.name != methods::CONNECTION_DESKTOP || self.desktop.is_some())
            && m.exists_in(self.protocol)
            && (self.profile == ConnectionProfile::Full || m.mcp)
    }

    /// Whether the peer's executable makes this connection of the desktop
    /// class. Never from what the client declares.
    fn is_desktop_exe(&self, exe: Option<&Path>) -> bool {
        #[cfg(debug_assertions)]
        if let Some(names) = &self.ctx.config.test_app_binaries {
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            return desktop::is_app_exe(exe, &names);
        }
        desktop::is_app_exe(exe, desktop::APP_BINARIES)
    }

    /// The requester and layer of this connection as of now (N5).
    fn connection_requester(&self) -> ConnectionRequester {
        match self.resolve() {
            Ok(r) => ConnectionRequester::Resolved {
                actor: r.who.actor.clone(),
                layer: self.layer(&r),
                // A narrowed connection never learns whether it could confirm: the same oracle
                // `requester.resolve` hides over `mcp` (D10; security review L-04).
                confirmable: r.confirmable && !self.narrowed,
            },
            Err(_) => ConnectionRequester::Unverified,
        }
    }

    fn incompatible(&mut self, request: &Request) -> After {
        if request.method == methods::DAEMON_REPLACE {
            return self.replace(request);
        }
        self.send(Response::err(
            Some(request.id.clone()),
            ErrorObject::new(code::INCOMPATIBLE_PROTOCOL, "incompatible protocol"),
        ));
        After::Close
    }

    fn dispatch(&mut self, request: &Request) -> After {
        let Some(spec) = methods::spec(&request.method) else {
            self.reply::<()>(&request.id, Err(not_found()));
            return After::Continue;
        };
        if spec.name == methods::HELLO {
            self.reply::<()>(
                &request.id,
                Err(ErrorObject::new(code::INVALID_REQUEST, "already greeted")),
            );
            return After::Continue;
        }
        // A reserved command asked over MCP is refused (and audited); any
        // other method outside the MCP allowlist does not exist for it. A
        // method newer than the connection's protocol does not exist either,
        // reserved or not (US-GRD-001: `guard.*` is protocol 7).
        if !spec.exists_in(self.protocol) || (!self.offered(spec) && !spec.reserved) {
            self.reply::<()>(&request.id, Err(not_found()));
            return After::Continue;
        }
        let reserved_like = spec.reserved || spec.name == methods::DAEMON_REPLACE;
        if reserved_like && !self.reserved_bucket.take() {
            self.ctx
                .logger
                .warn("reserved_rate_limited", &[("op", Field::Text(spec.name))]);
            self.reply::<()>(
                &request.id,
                Err(ErrorObject::new(code::RATE_LIMITED, "rate limited")),
            );
            return After::Continue;
        }
        // An agent in a loop hits its connection's read limit before any
        // check of its scope (US-MCP-005), then its requester's (S-03). A
        // write spends the requester's write budget whatever the client, so
        // its CLI shares the burst of its MCP server; an MCP connection's own
        // is spent when it is prepared. Only MCP reads spend the requester's
        // read budget: a CLI that polls status counts per connection and
        // against the global limit only. The developer and the hook client
        // hold no slot, so spend none.
        if !reserved_like {
            let write = write_route(spec.name).is_some();
            let mcp = self.is_mcp_client();
            let shared = write || (mcp && spec.mcp);
            let limits = &self.ctx.requester_limits;
            let allowed = (!mcp || write || self.mcp_read_bucket.take())
                && (!shared
                    || self.slot.as_ref().is_none_or(|slot| {
                        if write {
                            limits.take_write(slot.key())
                        } else {
                            limits.take_read(slot.key())
                        }
                    }));
            if !allowed {
                self.reply::<()>(
                    &request.id,
                    Err(ErrorObject::new(code::RATE_LIMITED, "rate limited")),
                );
                return After::Continue;
            }
        }
        // Every method that may modify a repo is served by one route, and
        // the only route that runs anything is the protected operation.
        if let Some(route) = write_route(spec.name) {
            let result = match route {
                WriteRoute::Protected => self.operation_run(request),
                WriteRoute::TimeMachine(_) if spec.name == methods::TM_UNDO => {
                    self.tm_undo(spec, request)
                }
                WriteRoute::TimeMachine(_) if spec.name == methods::TM_REDO => {
                    self.tm_redo(spec, request)
                }
                WriteRoute::TimeMachine(_) if spec.name == methods::TM_RESTORE => {
                    self.tm_restore(spec, request)
                }
                WriteRoute::TimeMachine(story) => self.tm_command(spec, request, story),
            };
            self.reply(&request.id, result);
            return After::Continue;
        }
        match spec.name {
            methods::OPERATION_DESCRIBE => {
                let result = request
                    .params::<NoParams>()
                    .map(|_| catalog::describe(self.is_mcp()));
                self.reply(&request.id, result);
            }
            methods::OPERATION_PREPARE => {
                let result = self.operation_prepare(request);
                self.reply(&request.id, result);
            }
            methods::OPERATION_CANCEL => {
                let result = self.operation_cancel(request);
                self.reply(&request.id, result);
            }
            methods::REQUESTER_RESOLVE => {
                let result = self.requester_resolve(request);
                self.reply(&request.id, result);
            }
            methods::TM_SNAPSHOT => {
                let story = spec.implemented_by.unwrap_or("US-TMC-006");
                let result = self.tm_command(spec, request, story);
                self.reply(&request.id, result);
            }
            methods::TM_TIMELINE => {
                let result = self.tm_timeline(request);
                self.reply(&request.id, result);
            }
            methods::TM_NOTICES => {
                let result = self.tm_notices(request);
                self.reply(&request.id, result);
            }
            methods::DIFF_WORKTREE => {
                // The pool answers it, out of order, unless it is refused now.
                if let Err(error) =
                    super::diff::start(self.ctx, &self.queries, &self.outbox, request)
                {
                    self.reply::<()>(&request.id, Err(error));
                }
            }
            methods::DIFF_COMMIT | methods::DIFF_BETWEEN => {
                if let Err(error) =
                    super::diff::commit::start(self.ctx, &self.queries, &self.outbox, request)
                {
                    self.reply::<()>(&request.id, Err(error));
                }
            }
            methods::DIFF_INDEX => {
                if let Err(error) =
                    super::diff::index::start(self.ctx, &self.queries, &self.outbox, request)
                {
                    self.reply::<()>(&request.id, Err(error));
                }
            }
            methods::GRAPH_LANES => {
                // The pool answers it, out of order, unless it is refused now.
                if let Err(error) =
                    super::graph::start(self.ctx, &self.queries, &self.outbox, request)
                {
                    self.reply::<()>(&request.id, Err(error));
                }
            }
            methods::REFS_LIST => {
                if let Err(error) =
                    super::refs::start(self.ctx, &self.queries, &self.outbox, request)
                {
                    self.reply::<()>(&request.id, Err(error));
                }
            }
            methods::LOG_PAGE => {
                if let Err(error) = super::history::start(
                    self.ctx,
                    &self.queries,
                    &self.log_cursors,
                    &self.outbox,
                    request,
                ) {
                    self.reply::<()>(&request.id, Err(error));
                }
            }
            methods::QUERY_CANCEL => {
                match request.params::<gitraptor_api::query::CancelParams>() {
                    // The answer goes out before the token is set (see `QueryTable::cancel`).
                    Ok(p) => self.queries.cancel(&p.request, |cancelled| {
                        self.reply(
                            &request.id,
                            Ok(gitraptor_api::query::CancelResult { cancelled }),
                        );
                    }),
                    Err(error) => {
                        self.reply::<gitraptor_api::query::CancelResult>(&request.id, Err(error));
                    }
                }
            }
            methods::PING => self.reply(&request.id, request.params::<NoParams>().map(|_| "pong")),
            methods::CONNECTION_ACCEPT => {
                let result = request.params().and_then(|p| self.connection_accept(p));
                self.reply(&request.id, result);
            }
            methods::CONNECTION_DESKTOP => {
                let result = request.params::<NoParams>().and_then(|_| {
                    self.desktop
                        .map(|d| gitraptor_api::desktop::DesktopResult {
                            reason: d.reason,
                            identity: d.identity,
                        })
                        .ok_or_else(not_found)
                });
                self.reply(&request.id, result);
            }
            methods::SCOPE_SNAPSHOT => {
                let result = request.params().and_then(|p| self.scope_snapshot(p));
                self.reply(&request.id, result);
            }
            methods::SCOPE_SUBSCRIBE => {
                let result = request.params().and_then(|p| self.scope_subscribe(p));
                self.reply(&request.id, result);
            }
            methods::PREDICTION_LIST => {
                let result = request
                    .params::<ListPredictionParams>()
                    .and_then(|p| self.prediction_list(&p));
                self.reply(&request.id, result);
            }
            methods::REPO_LOCATE => {
                let result = request.params().and_then(|p| self.repo_locate(p));
                self.reply(&request.id, result);
            }
            methods::ENGINE_SNAPSHOT => {
                let result = request.params::<NoParams>().map(|_| self.snapshot());
                self.reply(&request.id, result);
            }
            methods::ENGINE_RESOURCES => {
                let result = request.params::<NoParams>().map(|_| {
                    let mut result = self.ctx.resources.read();
                    if !self.has(methods::CAP_OBSERVATION_TIERS.name) {
                        result.observation = None;
                    }
                    result
                });
                self.reply(&request.id, result);
            }
            methods::EVENTS_SUBSCRIBE => {
                let result = request.params().and_then(|p| self.subscribe(p));
                self.reply(&request.id, result);
            }
            methods::EVENTS_UNSUBSCRIBE => {
                let result = request.params().and_then(|p| self.unsubscribe(p));
                self.reply(&request.id, result);
            }
            methods::AUDIT_LIST => {
                let result = request.params().and_then(|p| self.audit_list(p));
                self.reply(&request.id, result);
            }
            methods::EVENTS_HISTORY => {
                let result = request.params().and_then(|p| self.events_history(p));
                self.reply(&request.id, result);
            }
            methods::EVENTS_GAPS => {
                let result = request.params().and_then(|p| self.events_gaps(p));
                self.reply(&request.id, result);
            }
            methods::SESSIONS_LIST => {
                let result = request.params().and_then(|p| self.sessions_list(p));
                self.reply(&request.id, result);
            }
            methods::DAEMON_STOP => {
                let result = request
                    .params::<NoParams>()
                    .and_then(|_| self.reserved(spec, None));
                return self.stop_after(request, result, |requested_by| StopCause::StopCommand {
                    requested_by,
                });
            }
            methods::DAEMON_REPLACE => return self.replace(request),
            methods::REPO_ADD => {
                let result = self.repo_add(spec, request);
                self.reply(&request.id, result);
            }
            methods::REPO_RETIRE => {
                let result = self.repo_retire(spec, request);
                self.reply(&request.id, result);
            }
            // US-GRP-020 and US-GRP-022: with `repo`, because accepting a
            // discovered repo is `repo.add`.
            methods::DISCOVERY_ROOTS
            | methods::DISCOVERY_CANDIDATES
            | methods::DISCOVERY_ROOT_ADD
            | methods::DISCOVERY_ROOT_REMOVE
            | methods::DISCOVERY_DISMISS => {
                let result = self.discovery(spec, request);
                self.reply(&request.id, result);
            }
            methods::MCP_ENABLE | methods::MCP_DISABLE => {
                let result = self.mcp_mark(spec, request);
                self.reply(&request.id, result);
            }
            methods::MCP_ALLOWLIST => {
                let result = request
                    .params::<NoParams>()
                    .map(|_| methods::McpAllowlistResult {
                        repo_ids: self.ctx.mcp_repos.ids(),
                    });
                self.reply(&request.id, result);
            }
            methods::MCP_STATUS => {
                let result = request
                    .params::<methods::McpStatusParams>()
                    .and_then(|params| self.mcp_status(params));
                self.reply(&request.id, result);
            }
            methods::MCP_CONFLICTS => {
                let result = request
                    .params::<methods::McpConflictsParams>()
                    .and_then(|params| self.mcp_conflicts(params));
                self.reply(&request.id, result);
            }
            methods::REGISTRATION_REGISTER => {
                let result = self.registration_register(spec, request);
                self.reply(&request.id, result);
            }
            methods::REGISTRATION_WITHDRAW => {
                let result = self.registration_withdraw(spec, request);
                self.reply(&request.id, result);
            }
            methods::ATTRIBUTION_CORRECT => {
                let result = self.attribution_correct(spec, request);
                self.reply(&request.id, result);
            }
            methods::ATTRIBUTION_WITHDRAW => {
                let result = self.attribution_withdraw(spec, request);
                self.reply(&request.id, result);
            }
            // On this thread, never through the loop: the hook of an executor's own `git`
            // must not wait for anything (ADR-GRD-003, Enmienda Cockpit).
            methods::GUARD_EVALUATE => {
                let result = exception::evaluate_params(request).map(|p| {
                    // A hook call in flight until its answer: the `git` waiting for it may have
                    // changed files without writing its reflog yet, so no other calm of the
                    // worktree is taken meanwhile (only this call's own hook prior).
                    let in_flight = self.hook_in_flight(&p);
                    let caller = self.guard_caller(&p);
                    let served = self.guard_served(&p, &caller);
                    let policy = served.authorship_policy;
                    let mut decision = served.decision;
                    // The conscious exception before the prior (D11, D13): a decision it lets
                    // through still takes its prior, and `enforce` keeps it allowed.
                    let exception_note = self.exception_apply(&p, &mut decision);
                    // One decision per operation (ADR-GRD-003 § 6): the second line of the
                    // same `git` reuses the one `commit-msg` gave.
                    if let (
                        Some(git),
                        gitraptor_api::guard::Operation::Commit { stage },
                        Some(facts),
                    ) = (caller.git, &p.operation, &p.authorship)
                        && *stage == gitraptor_api::guard::CommitStage::CommitMsg
                        && caller.authorship
                        && decision.applied_effect == gitraptor_api::guard::Effect::Allow
                    {
                        self.ctx.commit_decisions.record(git, facts);
                    }
                    // Before the answer: the entry reaches the loop ahead of any later query,
                    // and the actor is read while the hook client is alive (US-GRD-005, D3).
                    // The prior snapshot goes before the log: a later change (US-GRD-017) can
                    // turn a failed one into a denial that the log records.
                    decision.prior_snapshot = self.hook_prior(
                        &p,
                        &decision,
                        in_flight
                            .as_ref()
                            .map(crate::timemachine::engine::HookInFlight::token),
                    );
                    // Before the log and the claims: both see the denial of an allowed
                    // destructive operation whose prior failed (BR-EDGE-005).
                    crate::guardrails::snapshot_required::enforce(&mut decision);
                    self.log_decision(&p, &decision, &caller, policy, &served.ignored);
                    if let Some(note) = exception_note {
                        self.exception_log(&p, &decision, note);
                    }
                    self.hook_claims(&p, &caller, &decision);
                    // After logging: the log keeps the product's own rule names, and the
                    // protection applies the same for a client that does not know them.
                    if !self.has(methods::CAP_GUARD_CONFIG_PROTECTION.name) {
                        crate::guardrails::config_guard::legacy_decision(&mut decision);
                    }
                    if !self.has(methods::CAP_GUARD_SNAPSHOT_REQUIRED.name) {
                        crate::guardrails::snapshot_required::legacy_decision(&mut decision);
                    }
                    drop(in_flight);
                    decision
                });
                self.reply(&request.id, result);
            }
            methods::GUARD_LOG => {
                let result = self.guard_log(request);
                self.reply(&request.id, result);
            }
            methods::GUARD_EXCEPTION => {
                let result = self.guard_exception(spec, request);
                self.reply(&request.id, result);
            }
            methods::GUARD_EXCEPTION_CHILD => {
                let result = self.guard_exception_child(spec, request);
                self.reply(&request.id, result);
            }
            methods::GUARD_EXCEPTION_END => {
                let result = self.guard_exception_end(request);
                self.reply(&request.id, result);
            }
            methods::GUARD_PLAN
            | methods::GUARD_STATUS
            | methods::GUARD_INSTALL
            | methods::GUARD_DECLINE
            | methods::GUARD_UNINSTALL
            | methods::GUARD_CANCEL
            | methods::GUARD_CONFIRM => {
                let result = self.guard(spec, request);
                self.reply(&request.id, result);
            }
            _ => {
                // Declared ahead of their stories: validated, authorized and
                // audited, then "not implemented".
                // Their parameters are not defined yet: none are accepted.
                let result = request
                    .params::<NoParams>()
                    .and_then(|_| self.reserved(spec, None));
                self.reply(&request.id, result);
            }
        }
        After::Continue
    }

    /// S4 (DS-US-GRP-007 § 7), before the reply while the hook's `git` waits: an allowed
    /// `reference-transaction` of an agent leaves its claims for the detector, and a commit the
    /// second line denies takes its `git`'s claims back.
    fn hook_claims(
        &self,
        params: &EvaluateParams,
        caller: &crate::guardrails::evaluate::Caller,
        decision: &gitraptor_api::guard::Decision,
    ) {
        use gitraptor_api::guard::{CommitStage, Effect, Operation};
        let allowed = decision.applied_effect == Effect::Allow;
        if let (
            Operation::Commit {
                stage: CommitStage::SecondLine,
            },
            false,
            Some(git),
        ) = (&params.operation, allowed, caller.git)
        {
            self.ctx.hook_claims.revoke(git);
        }
        // The form of the observed worktree roots, as for `mcp.status`.
        let cwd =
            || process_cwd(self.peer.pid).and_then(|p| gitraptor_git::paths::canonicalize(&p).ok());
        self.ctx.hook_claims.observe(
            self.peer,
            &self.ctx.checks(),
            params,
            allowed,
            cwd,
            gitraptor_api::clock::monotonic_ns(),
        );
    }

    /// The `hook-prior` snapshot of a destructive operation, taken inside the call while the
    /// hook's `git` waits (ADR-TMC-004 § 3). Nothing the hook sent localizes anything: the repo
    /// is the registry's, the worktree is the working directory of the hook process as the
    /// daemon reads it, and it goes through the same gate as every Time Machine command
    /// (`tm_scope_for`, then `observe::open_registered_worktree` in the capture).
    ///
    /// `None` (no field, no snapshot) when the connection did not ask for it, the operation is
    /// not one that needs it, it is not allowed, or the `git` is the executor's own (which has
    /// its guaranteed prior).
    fn hook_prior(
        &self,
        params: &EvaluateParams,
        decision: &gitraptor_api::guard::Decision,
        hook: Option<crate::timemachine::engine::HookToken>,
    ) -> Option<gitraptor_api::timemachine::HookPriorSnapshot> {
        use crate::timemachine::hook_prior;
        use gitraptor_api::guard::Effect;
        use gitraptor_api::timemachine::HookPriorSnapshot;
        if !self.has(methods::CAP_GUARD_PRIOR_SNAPSHOT.name)
            || !hook_prior::wants_prior(&params.operation)
            || decision.applied_effect != Effect::Allow
        {
            return None;
        }
        let checks = self.ctx.checks();
        let resolution = requester::resolve(self.peer, &checks, Some(&self.ctx.marks));
        if resolution
            .as_ref()
            .is_ok_and(|r| r.executor_operation.is_some())
        {
            return None;
        }
        // Attributing only names the row and picks the quota bucket: it grants nothing.
        let requester = resolution.map_or(Requester::Unattributed, |r| r.who.requester);
        let git = crate::guardrails::second_line::nearest_git(self.peer, &checks);
        let started = Instant::now();
        let taken = self.take_hook_prior(params, requester, git, started, hook);
        let (outcome, cause, reused) = match &taken {
            Ok(t) => ("complete", "none", t.reused),
            Err(cause) => ("failed", hook_prior_cause(*cause), false),
        };
        self.ctx.logger.info(
            "hook_prior",
            &[
                ("repo", Field::id(&params.repo_id)),
                ("outcome", Field::Text(outcome)),
                ("cause", Field::Text(cause)),
                (
                    "ms",
                    Field::Int(i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX)),
                ),
                ("reused", Field::Bool(reused)),
            ],
        );
        Some(match taken {
            Ok(t) => HookPriorSnapshot::Complete {
                snapshot_id: t.snapshot_id,
                reused: t.reused,
            },
            Err(cause) => HookPriorSnapshot::Failed { cause },
        })
    }

    fn take_hook_prior(
        &self,
        params: &EvaluateParams,
        requester: Requester,
        git: Option<crate::guardrails::second_line::GitProcess>,
        started: Instant,
        hook: Option<crate::timemachine::engine::HookToken>,
    ) -> Result<
        crate::timemachine::hook_prior::HookPriorTaken,
        gitraptor_api::timemachine::HookPriorFailure,
    > {
        use crate::timemachine::hook_prior::{self, HookPriorAsk, HookPriorError};
        use crate::timemachine::store::CaptureError;
        use gitraptor_api::timemachine::HookPriorFailure as Failure;
        let (Some(deps), Some(tm)) = (&self.ctx.tm_engine, &self.ctx.time_machine) else {
            return Err(Failure::Unavailable);
        };
        // The registry decides which repo and which directory; the hook's values are only
        // compared with it.
        let entry = self
            .ctx
            .guard
            .get(&params.repo_id)
            .filter(|e| e.common_dir == params.common_dir)
            .ok_or(Failure::Unavailable)?;
        // A protected repo the Time Machine no longer observes has no point to go back to: that
        // is `unavailable` (observe it again), not a folder problem.
        if !deps.repos.contains(&params.repo_id) {
            return Err(Failure::Unavailable);
        }
        let cwd = process_cwd(self.peer.pid)
            .and_then(|p| gitraptor_git::paths::canonicalize(&p).ok())
            .ok_or(Failure::NoWorktree)?;
        // The gate of every Time Machine command: the folder must be a worktree of an observed
        // repo, and that repo must be the one the registry names.
        match tm_scope_for(tm.backend.as_ref(), false, Some(&cwd), None) {
            Ok(repo) if repo.repo.repo_id == params.repo_id => {}
            _ => return Err(Failure::NoWorktree),
        }
        let ask = HookPriorAsk {
            repo_id: params.repo_id.clone(),
            worktree: cwd,
            common_dir: PathBuf::from(entry.common_dir),
            requester,
            git,
        };
        // The calm leaves out the `git` commands waiting for this hook and this call itself; with
        // the chain unknown, nothing is left out and the prior ends at its deadline.
        let chain =
            crate::guardrails::permissions::git_ancestor_pids(self.peer, &self.ctx.checks());
        let ex = crate::timemachine::engine::CalmExclusions {
            pids: chain.as_deref().unwrap_or_default(),
            own_hook: hook,
        };
        hook_prior::capture_excluding(
            deps,
            &ask,
            &ex,
            manual::wall_now_ms(),
            started + hook_prior::deadline(),
        )
        .map_err(|e| match e {
            HookPriorError::Quota(_) => Failure::QuotaExceeded,
            HookPriorError::NoSpace => Failure::NoSpace,
            HookPriorError::TimeLimit => Failure::TimeLimit,
            HookPriorError::Discarded => Failure::Discarded,
            HookPriorError::NoWorktree
            | HookPriorError::Capture(CaptureError::Read(gitraptor_git::ReadError::Untrusted(_))) => {
                Failure::NoWorktree
            }
            HookPriorError::Unavailable => Failure::Unavailable,
            HookPriorError::Capture(_) => Failure::Internal,
        })
    }

    /// The hook call in flight on the worktree the hook runs in, when the Time Machine observes
    /// its repo: dropped with the answer.
    fn hook_in_flight(
        &self,
        params: &EvaluateParams,
    ) -> Option<crate::timemachine::engine::HookInFlight> {
        let deps = self.ctx.tm_engine.as_ref()?;
        let cwd =
            process_cwd(self.peer.pid).and_then(|p| gitraptor_git::paths::canonicalize(&p).ok())?;
        Some(deps.engine.hook_begin(&params.repo_id, &cwd))
    }

    /// What the daemon knows of a hook client (US-GRD-018): the actor and the worktree are
    /// resolved only for a commit, the one operation whose rules read them.
    fn guard_caller(&self, params: &EvaluateParams) -> crate::guardrails::evaluate::Caller {
        let authorship = self.has(methods::CAP_GUARD_AUTHORSHIP.name);
        // US-GRD-007: the actor and the worktree of every governed operation, for the
        // permissions and an `ask` that depends on who acts.
        let permissions = self.has(methods::CAP_GUARD_PERMISSIONS.name);
        let movement = matches!(
            params.operation,
            gitraptor_api::guard::Operation::RefTransaction { .. }
                | gitraptor_api::guard::Operation::Push { .. }
        );
        // US-GRD-008: the actor of a branch movement or a push, for the rules that tell an agent
        // from the person. Resolved only for a connection that asked for it.
        let policies = self.has(methods::CAP_GUARD_POLICIES.name) && movement;
        // US-GRD-009: the same for the diff size and the commit format of a branch movement.
        let commit_policies = self.has(methods::CAP_GUARD_COMMIT_POLICIES.name)
            && matches!(
                params.operation,
                gitraptor_api::guard::Operation::RefTransaction { .. }
            );
        if policies
            || commit_policies
            || (permissions
                && !matches!(
                    params.operation,
                    gitraptor_api::guard::Operation::Commit { .. }
                ))
        {
            let checks = self.ctx.checks();
            let (actor, asked_by) = crate::guardrails::actor::resolve_for_ask(
                self.peer,
                &checks,
                Some(&self.ctx.marks),
            );
            return crate::guardrails::evaluate::Caller {
                actor,
                asked_by: Some(asked_by),
                cwd: process_cwd(self.peer.pid),
                authorship,
                policies,
                commit_policies,
                permissions,
                chain: ((permissions || commit_policies)
                    && (crate::guardrails::permissions::moves_a_branch(&params.operation)
                        || crate::guardrails::commit_policies::writes_remote_tracking(
                            &params.operation,
                        )))
                .then(|| crate::guardrails::permissions::git_chain(self.peer, &checks)),
                ..Default::default()
            };
        }
        if !(authorship || permissions)
            || !matches!(
                params.operation,
                gitraptor_api::guard::Operation::Commit { .. }
            )
        {
            return crate::guardrails::evaluate::Caller {
                authorship,
                ..Default::default()
            };
        }
        use crate::guardrails::second_line;
        use gitraptor_api::guard::{CommitStage, Operation};
        let checks = self.ctx.checks();
        let (actor, asked_by) =
            crate::guardrails::actor::resolve_for_ask(self.peer, &checks, Some(&self.ctx.marks));
        // The `git` behind the hook only matters for an agent's commit.
        let git = actor.and_then(|_| second_line::nearest_git(self.peer, &checks));
        let second_line_skip = match params.operation {
            Operation::Commit {
                stage: CommitStage::SecondLine,
            } => {
                !self.has(methods::CAP_GUARD_AUTHORSHIP_SECOND_LINE.name)
                    || git
                        .zip(params.authorship.as_ref())
                        .is_some_and(|(g, f)| self.ctx.commit_decisions.contains(g, f))
                    || !second_line::evaluates(git, &checks)
            }
            _ => false,
        };
        crate::guardrails::evaluate::Caller {
            actor,
            cwd: process_cwd(self.peer.pid),
            authorship,
            git,
            second_line_skip,
            policies: false,
            commit_policies: false,
            permissions,
            chain: None,
            asked_by: Some(asked_by),
        }
    }

    /// The decision of `guard.evaluate` by who the hook's `git` belongs to: a direct child of a
    /// governed plan inherits it (or is decided again with the plan, D6); anyone else, a
    /// grandchild included, is decided as any hook (H-01). Never takes a repo's lock.
    fn guard_served(
        &self,
        params: &EvaluateParams,
        caller: &crate::guardrails::evaluate::Caller,
    ) -> crate::guardrails::evaluate::Served {
        use crate::guardrails::link::{self, Link};
        if let Link::Child(child) = link::classify(self.peer, &self.ctx.checks(), &self.ctx.marks)
            && child.binding.is_some()
        {
            let cwd = caller.cwd.clone().or_else(|| process_cwd(self.peer.pid));
            return link::serve_child(&self.ctx.guard, params, &child, cwd.as_deref());
        }
        crate::guardrails::evaluate::serve_audited(&self.ctx.guard, params, caller)
    }

    /// Hands the decision log entry of a decision to the loop, never waiting (US-GRD-005):
    /// over the in-flight cap the occurrence is only counted (D4).
    fn log_decision(
        &self,
        params: &EvaluateParams,
        decision: &gitraptor_api::guard::Decision,
        caller: &crate::guardrails::evaluate::Caller,
        policy: Option<&'static str>,
        ignored: &[gitraptor_policy::layers::IgnoredRelaxation],
    ) {
        use crate::guardrails::log;
        if decision.applied_effect == gitraptor_api::guard::Effect::Allow
            && decision.notices.is_empty()
            && policy != Some("flexible")
            && ignored.is_empty()
        {
            return;
        }
        // Git runs the hook in the repo it acts on: a client whose working directory is not in
        // the repo of `commonDir` does not write to that repo's log.
        let Some(cwd) = caller
            .cwd
            .clone()
            .or_else(|| process_cwd(self.peer.pid))
            // The drive form on Windows (no `\\?\` prefix) in what the log shows and compares.
            .and_then(|cwd| cwd.canonicalize().ok())
            .map(gitraptor_policy::guard::fastpath::simplified)
        else {
            return;
        };
        let Some(reader) =
            crate::guardrails::authorship::worktree_reader(&cwd, Path::new(&params.common_dir))
        else {
            return;
        };
        let branch = reader.head().ok().and_then(|head| head.branch);
        let checks = self.ctx.checks();
        let (actor, link) =
            crate::guardrails::actor::resolve_logged(self.peer, &checks, Some(&self.ctx.marks));
        // The direct child's decision is its plan's, logged once by the plan (D6, D8).
        let under_executor = matches!(link, crate::guardrails::link::Link::Child(_));
        let (at_ms, utc_offset_s) = crate::watch::wall_now();
        let ctx = log::LogContext {
            actor,
            under_executor,
            worktree: Some(cwd.to_string_lossy().into_owned()),
            branch,
            authorship_policy: policy.map(str::to_owned),
            at_ms,
            utc_offset_s,
        };
        let sink = self.ctx.guard.log();
        // The decision's own entry, then the notice of an ignored relaxation (same decision
        // id): both take the same road, never waiting.
        for entry in [
            log::entry(params, decision, &ctx),
            crate::guardrails::config_guard::relax_entry(params, decision, ignored, &ctx),
        ]
        .into_iter()
        .flatten()
        {
            if !sink.try_reserve() {
                sink.overflow(&entry);
            } else if !self.ctx.control.guard_record(entry) {
                sink.release();
            }
        }
    }

    /// `repo.add` (US-GRP-001): parameters checked lexically, then the
    /// daemon authorizes and audits, and only then is the path read. An
    /// agent cannot make the daemon probe the file system.
    fn repo_add(&self, spec: &MethodSpec, request: &Request) -> Result<RepoAddResult, ErrorObject> {
        let params: RepoAddParams = request.params()?;
        let path = validate::client_path(&params.path).map_err(invalid)?;
        self.reserved(spec, None)?;
        let t_recv = gitraptor_api::clock::monotonic_ns();
        let common_dir = match crate::observe::locate(&path) {
            Ok(common_dir) => common_dir,
            Err(reason) => {
                // A discovered repo deleted before it was accepted stops
                // being proposed (US-GRP-022); one that is only unreadable
                // or untrusted stays.
                if reason == RepoRejection::NotARepo {
                    self.ctx.control.discovery_forget(path);
                }
                return Err(rejected(reason));
            }
        };
        // Against the base branch without the profile; the daemon loop
        // counts again if the repo's store keeps a confirmed one.
        let read = crate::observe::reconcile(&common_dir, &crate::observe::base_branch(None))
            .map_err(|_| rejected(RepoRejection::Unreadable))?;
        let t_computed = gitraptor_api::clock::monotonic_ns();
        self.ctx
            .control
            .repo_add(RepoAddRequest {
                common_dir,
                read,
                t_recv,
                t_computed,
            })
            .map(|mut result| {
                if !self.has(methods::CAP_SCOPE_ACTIVITY.name) {
                    result.repo.without_activity();
                }
                if !self.has(methods::CAP_OBSERVATION_TIERS.name) {
                    result.repo.without_tier();
                }
                shape_special_states(
                    self.has(methods::CAP_OBSERVATION_SPECIAL_STATES.name),
                    std::slice::from_mut(&mut result.repo),
                );
                shape_change_attribution(
                    self.has(methods::CAP_OBSERVATION_CHANGE_ATTRIBUTION.name),
                    std::slice::from_mut(&mut result.repo),
                );
                shape_worktree_origin(
                    self.has(methods::CAP_OBSERVATION_WORKTREE_ORIGIN.name),
                    std::slice::from_mut(&mut result.repo),
                );
                self.kept_temps(std::slice::from_mut(&mut result.repo));
                result
            })
            .map_err(repo_command_error)
    }

    /// `discovery.*` (US-GRP-020, US-GRP-022). The reserved ones are
    /// authorized and audited before the daemon reads anything at the path,
    /// like `repo.add`; the loop validates the root (SEC-15) and owns the
    /// profile.
    fn discovery(
        &self,
        spec: &MethodSpec,
        request: &Request,
    ) -> Result<serde_json::Value, ErrorObject> {
        use crate::daemon::{DiscoveryError, DiscoveryRequest};
        use gitraptor_api::discovery::{
            CandidatesResult, DismissResult, PathParams, RootAddParams, RootsResult,
        };
        fn unavailable() -> ErrorObject {
            ErrorObject::new(code::INTERNAL, "discovery unavailable")
        }
        let failed = |err: DiscoveryError| match err {
            DiscoveryError::Rejected(data) => {
                ErrorObject::new(methods::ROOT_REJECTED.code, "root rejected").with_data(data)
            }
            DiscoveryError::Broad(data) => {
                ErrorObject::new(methods::ROOT_BROAD.code, "broad root").with_data(data)
            }
            DiscoveryError::UnknownRoot => {
                ErrorObject::new(methods::ROOT_UNKNOWN.code, "not a declared root")
            }
            DiscoveryError::NotACandidate => {
                ErrorObject::new(methods::NOT_A_CANDIDATE.code, "not a discovered repo")
            }
            DiscoveryError::Failed => unavailable(),
        };
        let control = &self.ctx.control;
        let value = match spec.name {
            methods::DISCOVERY_ROOTS => {
                let roots = control
                    .discovery(DiscoveryRequest::Roots)
                    .flatten()
                    .ok_or_else(unavailable)?;
                serde_json::to_value(RootsResult { roots })
            }
            methods::DISCOVERY_CANDIDATES => {
                let candidates = control
                    .discovery(DiscoveryRequest::Candidates)
                    .flatten()
                    .ok_or_else(unavailable)?;
                serde_json::to_value(CandidatesResult { candidates })
            }
            methods::DISCOVERY_ROOT_ADD => {
                let params: RootAddParams = request.params()?;
                let path = validate::client_path(&params.path).map_err(invalid)?;
                self.reserved(spec, None)?;
                let ctx = control
                    .discovery(DiscoveryRequest::Context)
                    .ok_or_else(unavailable)?;
                let root = crate::daemon::prepare_root(&path, &ctx, params.confirm_broad)
                    .map_err(failed)?;
                let result = control
                    .discovery(|reply| DiscoveryRequest::RootAdd {
                        root: Box::new(root),
                        reply,
                    })
                    .ok_or_else(unavailable)?
                    .map_err(failed)?;
                serde_json::to_value(result)
            }
            methods::DISCOVERY_ROOT_REMOVE => {
                let params: PathParams = request.params()?;
                let path = validate::client_path(&params.path).map_err(invalid)?;
                self.reserved(spec, None)?;
                let result = control
                    .discovery(|reply| DiscoveryRequest::RootRemove { path, reply })
                    .ok_or_else(unavailable)?
                    .map_err(failed)?;
                serde_json::to_value(result)
            }
            _ => {
                let params: PathParams = request.params()?;
                let path = validate::client_path(&params.path).map_err(invalid)?;
                self.reserved(spec, None)?;
                let path = control
                    .discovery(|reply| DiscoveryRequest::Dismiss { path, reply })
                    .ok_or_else(unavailable)?
                    .map_err(failed)?;
                serde_json::to_value(DismissResult { path })
            }
        };
        value.map_err(|_| unavailable())
    }

    /// `guard.*` (US-GRD-001, US-GRD-003): the reserved ones are authorized and audited before
    /// the path is read, like `repo.add`; the loop then acts on an observed repo only. The
    /// accepted `guard.uninstall` audit is the announcement every client receives (D5).
    fn guard(
        &self,
        spec: &MethodSpec,
        request: &Request,
    ) -> Result<serde_json::Value, ErrorObject> {
        use crate::guardrails::confirm::Step;
        use gitraptor_api::guard::{
            GuardConfirmParams, GuardConfirmResult, GuardUninstallParams, GuardUninstallRefusedData,
        };
        let mut step = Step::Plan;
        let (path, confirm) = if spec.name == methods::GUARD_UNINSTALL {
            let params: GuardUninstallParams = request.params()?;
            (params.path, params.confirm)
        } else if spec.name == methods::GUARD_CONFIRM {
            let params: GuardConfirmParams = request.params()?;
            step = match (params.accept, params.confirm) {
                (None, None) => Step::Plan,
                (Some(fingerprint), None) => Step::Accept(fingerprint),
                (None, Some(action_id)) => Step::Apply(action_id),
                (Some(_), Some(_)) => {
                    return Err(ErrorObject::new(
                        code::INVALID_PARAMS,
                        "accept and confirm are exclusive",
                    ));
                }
            };
            (params.path, None)
        } else {
            let params: GuardRepoParams = request.params()?;
            (params.path, None)
        };
        let path = validate::client_path(&path).map_err(invalid)?;
        if spec.name == methods::GUARD_CONFIRM && step == Step::Plan {
            // Showing the plan has no effect: only a refusal is audited, so nothing reads as
            // confirmed before the developer says yes.
            self.reserved_quiet(spec)?;
        } else if spec.reserved {
            self.reserved(spec, None)?;
        }
        let common_dir = crate::observe::locate(&path).map_err(rejected)?;
        let requester = crate::guardrails::pending::Requester {
            pid: self.peer.pid,
            start_us: self.peer.start_us,
        };
        let kind = match spec.name {
            methods::GUARD_PLAN => GuardRequest::Plan,
            methods::GUARD_INSTALL => GuardRequest::Install {
                repair: self.has(methods::CAP_GUARD_PROTECTION.name),
            },
            methods::GUARD_DECLINE => GuardRequest::Decline,
            methods::GUARD_UNINSTALL => match confirm {
                None => GuardRequest::UninstallRequest {
                    requester,
                    recovery: self.has(methods::CAP_GUARD_RECOVERY.name),
                },
                Some(action_id) => GuardRequest::UninstallApply {
                    action_id,
                    requester,
                    recovery: self.has(methods::CAP_GUARD_RECOVERY.name),
                },
            },
            methods::GUARD_CANCEL => GuardRequest::Cancel(requester, {
                let checks = self.ctx.checks();
                crate::guardrails::actor::resolve_logged(self.peer, &checks, Some(&self.ctx.marks))
                    .0
            }),
            methods::GUARD_CONFIRM => GuardRequest::Confirm { step, requester },
            _ => GuardRequest::Status,
        };
        let confirming = spec.name == methods::GUARD_CONFIRM;
        let value =
            match self.ctx.control.guard(common_dir, kind) {
                GuardReply::Plan(mut plan) => {
                    self.guard_shape_plan(&mut plan);
                    serde_json::to_value(*plan)
                }
                GuardReply::Status(mut status) => {
                    self.guard_shape_status(&mut status);
                    serde_json::to_value(*status)
                }
                GuardReply::Uninstall(mut result) => {
                    self.guard_shape_status(&mut result.status);
                    if !self.has(methods::CAP_GUARD_RECOVERY.name) {
                        result.restores_hooks_path = None;
                    }
                    serde_json::to_value(*result)
                }
                GuardReply::Confirm(result) => serde_json::to_value(*result),
                GuardReply::NotObserved if confirming => {
                    serde_json::to_value(GuardConfirmResult::NotObserved)
                }
                GuardReply::NotObserved => return Err(rejected(RepoRejection::NotObserved)),
                GuardReply::Rejected(blockers) => {
                    return Err(ErrorObject::new(code::GUARD_REJECTED, "install refused")
                        .with_data(GuardRejectedData {
                            blockers: self.guard_blockers(blockers),
                        }));
                }
                GuardReply::UninstallRefused(refused) => {
                    return Err(ErrorObject::new(
                        methods::GUARD_UNINSTALL_REFUSED.code,
                        "uninstall refused",
                    )
                    .with_data(GuardUninstallRefusedData {
                        reason: refused.reason,
                        remaining_ms: refused.remaining_ms,
                    }));
                }
                GuardReply::Failed => {
                    return Err(ErrorObject::new(code::INTERNAL, "guardrails unavailable"));
                }
                GuardReply::Exception(result) => serde_json::to_value(*result),
                GuardReply::ExceptionRefused(data) => return Err(exception::refused_data(data)),
                GuardReply::StepFailed(data) => {
                    return Err(guard_failed(
                        self.has(methods::CAP_GUARD_RECOVERY.name),
                        data,
                    ));
                }
            };
        value.map_err(|_| ErrorObject::new(code::INTERNAL, "encode"))
    }

    /// `chain-impossible` reads `prior-hooks` for a connection without `guard.prior-hooks`.
    fn guard_blockers(
        &self,
        blockers: Vec<gitraptor_api::guard::InstallBlocker>,
    ) -> Vec<gitraptor_api::guard::InstallBlocker> {
        use gitraptor_api::guard::InstallBlocker;
        if self.has(methods::CAP_GUARD_PRIOR_HOOKS.name) {
            return blockers;
        }
        let mut out: Vec<InstallBlocker> = Vec::new();
        for b in blockers {
            let b = if b == InstallBlocker::ChainImpossible {
                InstallBlocker::PriorHooks
            } else {
                b
            };
            if !out.contains(&b) {
                out.push(b);
            }
        }
        out
    }

    /// The fields of `guard.status` a connection has the capability for.
    fn guard_shape_status(&self, status: &mut gitraptor_api::guard::GuardStatus) {
        // An older client only knows the two states of the hooks half.
        if !self.has(methods::CAP_GUARD_PROTECTION_LAYERS.name) {
            status.state = status.state.downgraded();
        }
        if !self.has(methods::CAP_GUARD_PENDING_ACTION.name) {
            status.pending = None;
        }
        if !self.has(methods::CAP_GUARD_EXCEPTION.name) {
            exception::legacy_status(status);
        }
        // The team confirmation: an older client could not decode it, and the MCP layer never
        // gets the hint to confirm.
        if !self.has(methods::CAP_GUARD_TEAM_CONFIRMATION.name) {
            crate::guardrails::team_status::legacy_status(status);
        }
        if self.is_mcp() {
            status.confirm = None;
        }
        if !self.has(methods::CAP_GUARD_PROTECTION.name) {
            status.hooks = None;
            status.diagnostics.clear();
            status.minimum_set = None;
        }
        // A diagnostic an older client cannot read.
        if !self.has(methods::CAP_GUARD_RECOVERY.name) {
            status
                .diagnostics
                .retain(|d| *d != gitraptor_api::guard::Diagnostic::LeftoverFolder);
        }
        status.last_refusal = self.guard_blockers(std::mem::take(&mut status.last_refusal));
        if !self.has(methods::CAP_GUARD_PERMISSIONS.name) {
            crate::guardrails::permissions::legacy_not_preventable(&mut status.not_preventable);
        }
        if !self.has(methods::CAP_GUARD_COMMIT_POLICIES.name) {
            crate::guardrails::commit_policies::legacy_not_preventable(&mut status.not_preventable);
        }
    }

    /// The fields of `guard.plan` a connection has the capability for.
    fn guard_shape_plan(&self, plan: &mut gitraptor_api::guard::GuardPlan) {
        if !self.has(methods::CAP_GUARD_PRIOR_HOOKS.name) {
            plan.prior = None;
        }
        if !self.has(methods::CAP_GUARD_PROTECTION.name) {
            plan.repair = None;
        }
        plan.blockers = self.guard_blockers(std::mem::take(&mut plan.blockers));
        if !self.has(methods::CAP_GUARD_PERMISSIONS.name) {
            crate::guardrails::permissions::legacy_not_preventable(&mut plan.not_preventable);
        }
        if !self.has(methods::CAP_GUARD_COMMIT_POLICIES.name) {
            crate::guardrails::commit_policies::legacy_not_preventable(&mut plan.not_preventable);
        }
        self.guard_shape_status(&mut plan.status);
    }

    /// `guard.log` (US-GRD-005): read-only and not reserved; the loop answers, after
    /// writing what the connections counted.
    fn guard_log(
        &self,
        request: &Request,
    ) -> Result<gitraptor_api::guard::GuardLogResult, ErrorObject> {
        use gitraptor_api::guard::{GuardLogParams, MAX_LOG_PAGE};
        let params: GuardLogParams = request.params()?;
        let path = validate::client_path(&params.path).map_err(invalid)?;
        let common_dir = crate::observe::locate(&path).map_err(rejected)?;
        let limit = params.limit.unwrap_or(50).clamp(1, MAX_LOG_PAGE);
        // Without `guard.config-protection` the notices of the configuration are left out in
        // the query, so the page fills to `limit` and the totals come from the same set.
        let legacy = !self.has(methods::CAP_GUARD_CONFIG_PROTECTION.name);
        // The layer is filtered in the query, so the page fills to `limit`. A connection
        // without `guard.log-layers` only sees the hooks' entries: asking for another layer
        // reads an empty page, never the hooks' entries.
        let blind = params
            .layer
            .is_some_and(|l| l != gitraptor_api::guard::LogLayer::Hooks)
            && !self.has(methods::CAP_GUARD_LOG_LAYERS.name);
        match self
            .ctx
            .control
            .guard_log(common_dir, params.since_ms, limit, legacy, params.layer)
        {
            GuardLogReply::Log(log) => {
                let mut log = *log;
                if !self.has(methods::CAP_GUARD_EXCEPTION.name) {
                    exception::legacy_log(&mut log);
                }
                // A connection without `guard.protection` never sees the changes of state.
                if !self.has(methods::CAP_GUARD_PROTECTION.name) {
                    log.entries
                        .retain(|e| e.kind != gitraptor_api::guard::LogKind::ProtectionState);
                }
                // Without `guard.log-layers` only the hooks' entries are listed; the summary
                // counts them all.
                if !self.has(methods::CAP_GUARD_LOG_LAYERS.name) {
                    log.entries
                        .retain(|e| e.layer == gitraptor_api::guard::LogLayer::Hooks);
                }
                // The allowlist's transitions need the four states to be read.
                if !self.has(methods::CAP_GUARD_PROTECTION_LAYERS.name) {
                    log.entries.retain(|e| {
                        !matches!(
                            e.operation,
                            gitraptor_api::guard::LoggedOperation::McpAllowlist { .. }
                        )
                    });
                }
                if blind {
                    log.entries.clear();
                }
                // The denials of the configuration read as a path.
                if legacy {
                    crate::guardrails::config_guard::legacy_log(&mut log);
                }
                // A failed prior reads as an internal error, still a denial.
                if !self.has(methods::CAP_GUARD_SNAPSHOT_REQUIRED.name) {
                    crate::guardrails::snapshot_required::legacy_log(&mut log);
                }
                // The permissions per operation are left out; the summary still counts them.
                if !self.has(methods::CAP_GUARD_PERMISSIONS.name) {
                    crate::guardrails::permissions::legacy_log(&mut log);
                }
                if !self.has(methods::CAP_GUARD_COMMIT_POLICIES.name) {
                    crate::guardrails::commit_policies::legacy_log(&mut log);
                }
                Ok(log)
            }
            GuardLogReply::NotObserved => Err(rejected(RepoRejection::NotObserved)),
            GuardLogReply::Failed => {
                Err(ErrorObject::new(code::INTERNAL, "guardrails unavailable"))
            }
        }
    }

    /// `repo.retire` (US-GRP-001): stops observing; the data is kept.
    fn repo_retire(
        &self,
        spec: &MethodSpec,
        request: &Request,
    ) -> Result<RepoRetireResult, ErrorObject> {
        let params: RepoRetireParams = request.params()?;
        // A connection narrowed by its requester (TS-GRP-010 D15) cannot read the repo ids:
        // its attempt is decided and audited first, without an id, so an agent's CLI meets the
        // engine's refusal. It only refuses earlier; nothing else changes.
        if self.narrowed && !valid_repo_id(&params.repo_id) {
            self.reserved(spec, None)?;
        }
        if !valid_repo_id(&params.repo_id) {
            return Err(ErrorObject::new(code::INVALID_PARAMS, "invalid repo_id"));
        }
        self.reserved(spec, Some(params.repo_id.clone()))?;
        self.ctx
            .control
            .repo_retire(params.repo_id)
            .map_err(repo_command_error)
    }

    /// `mcp.enable` and `mcp.disable` (US-MCP-002): like `repo.add`, the
    /// parameters are checked lexically, then the daemon authorizes and
    /// audits, and only then is the path read.
    fn mcp_mark(
        &self,
        spec: &MethodSpec,
        request: &Request,
    ) -> Result<methods::McpRepoResult, ErrorObject> {
        let params: methods::McpRepoParams = request.params()?;
        let path = validate::client_path(&params.path).map_err(invalid)?;
        self.reserved(spec, None)?;
        let common_dir = crate::observe::locate(&path).map_err(rejected)?;
        self.ctx
            .control
            .mcp_mark(common_dir, spec.name == methods::MCP_ENABLE)
            .map_err(|err| match err {
                crate::daemon::McpMarkError::NotObserved => rejected(RepoRejection::NotObserved),
                crate::daemon::McpMarkError::Internal => {
                    ErrorObject::new(code::INTERNAL, "profile unavailable")
                }
            })
    }

    /// `mcp.status` (US-MCP-003, US-MCP-004, ADR-MCP-001 § 2): the repo and the worktree come
    /// from the caller's working folder, read by the daemon between two checks of the caller's
    /// identity. The checks go in this order: identity, scope, allowlist, availability, cursor.
    /// Every refusal before the answer carries no data of any repo. Without
    /// `mcp.status-full` the answer is the short one, and what cannot be read is "not observed".
    fn mcp_status(
        &self,
        params: methods::McpStatusParams,
    ) -> Result<methods::McpStatus, ErrorObject> {
        let full = self.has(methods::CAP_MCP_STATUS_FULL.name);
        if !full && params.cursor.is_some() {
            return Err(ErrorObject::new(code::INVALID_PARAMS, "invalid params"));
        }
        self.resolve()?;
        // The form of the observed worktree roots (on Windows, the drive form, not `\\?\C:\…`).
        let cwd =
            process_cwd(self.peer.pid).and_then(|p| gitraptor_git::paths::canonicalize(&p).ok());
        let who = self.resolve()?.who;
        let (_, shared) = self.ctx.bus.snapshot();
        let last = self.mcp_last.lock().ok().and_then(|last| last.clone());
        let (r, located) =
            match mcp_status::locate_with_last(cwd.as_deref(), &shared.repos, last.as_ref()) {
                mcp_status::Located::Outside => return Err(scope_refused(ScopeError::NotObserved)),
                mcp_status::Located::Missing { repo } => (repo, None),
                mcp_status::Located::Worktree { repo, worktree } => (repo, Some(worktree)),
            };
        let repo = shared
            .repos
            .get(r)
            .ok_or_else(|| scope_refused(ScopeError::NotObserved))?;
        let allowed = crate::timemachine::protected::McpAllowlist::allows(
            self.ctx.mcp_repos.as_ref(),
            &repo.repo_id,
        );
        let Some(w) = located else {
            // The worktree was deleted: the allowlist still comes first.
            return Err(if allowed {
                mcp_unavailable(full, McpUnavailable::WorktreeMissing)
            } else {
                scope_refused(ScopeError::NotAllowlisted)
            });
        };
        let worktree = repo
            .worktrees
            .get(w)
            .ok_or_else(|| scope_refused(ScopeError::NotObserved))?;
        let homes = crate::observe::home_folders();
        // The allowlist answers before anything is read from the disk for this repo.
        if !allowed {
            return Err(scope_refused(ScopeError::NotAllowlisted));
        }
        let facts = mcp_status::facts(repo, w, &homes);
        match mcp_status::admit(allowed, repo, w, &facts) {
            Err(mcp_status::Refusal::NotAllowlisted) => {
                return Err(scope_refused(ScopeError::NotAllowlisted));
            }
            Err(mcp_status::Refusal::Unavailable(reason)) => {
                self.remember_scope(repo, worktree);
                return Err(mcp_unavailable(full, reason));
            }
            Ok(()) => self.remember_scope(repo, worktree),
        }
        let entry = params
            .cursor
            .as_deref()
            .map(|cursor| self.cursor_entry(cursor, &repo.repo_id))
            .transpose()?;
        // A cursor of `mcp.conflicts` is not one of this list.
        if matches!(entry, Some(mcp_status::CursorEntry::Conflicts { .. })) {
            return Err(ErrorObject::new(code::NOT_FOUND, "cursor not found"));
        }

        let action = matches!(who.actor, gitraptor_api::Actor::Unattributed)
            .then_some(methods::McpStatusAction::RegisterToWrite);
        let branch = mcp_status::branch_of(worktree)
            .filter(|_| self.has(methods::CAP_MCP_STATUS_BRANCH.name));
        let own_session = match &who.requester {
            Requester::Agent { session_id, .. } => Some(session_id.clone()),
            Requester::Unattributed => None,
        };
        let mut status = methods::McpStatus {
            repo_id: repo.repo_id.clone(),
            repo_state: repo.state,
            worktree: mcp_status::worktree_name(worktree.path.raw()),
            branch,
            main: worktree.main,
            requester: who.actor,
            action,
            here: None,
            repo: None,
            page: None,
        };
        if !full {
            return Ok(status);
        }
        if let Some(mcp_status::CursorEntry::Paths { root, after, .. }) = entry {
            let own = Path::new(worktree.path.raw());
            self.mcp_paths_page(&mut status, repo, (&root, own), after, &homes)?;
            return Ok(status);
        }
        // The ahead/behind as of now, as in the snapshot (US-GRP-012, D5).
        let mut fresh = [repo.clone()];
        crate::observe::refresh_divergence(&mut fresh, &shared.divergence, &self.ctx.divergence);
        let [fresh] = fresh;
        let context = self
            .ctx
            .control
            .mcp_context(&repo.repo_id)
            .ok_or_else(|| ErrorObject::new(code::INTERNAL, "status unavailable"))?;
        if let Some(mcp_status::CursorEntry::Worktrees { after, .. }) = entry {
            self.mcp_worktrees_page(&mut status, &fresh, w, &context, after.as_deref())?;
            return Ok(status);
        }
        let (here, mut repo_part) =
            mcp_status::default_status(&fresh, w, &context, own_session.as_deref(), now_ms());
        if shared.engine.state == EngineStateView::WaitingForGit {
            repo_part.engine = Some(methods::McpEngineState::WaitingForGit);
        }
        if !self.has(methods::CAP_GUARD_TEAM_CONFIRMATION.name) {
            repo_part
                .diagnostics
                .retain(|d| !crate::guardrails::team_status::is_new_diagnostic(*d));
        }
        status.here = here;
        if let Some(changes) = status.here.as_mut().and_then(|h| h.changes.as_mut()) {
            changes.cursor = self.mint_cursor(mcp_status::CursorEntry::Paths {
                repo_id: repo.repo_id.clone(),
                root: PathBuf::from(worktree.path.raw()),
                after: None,
            })?;
        }
        if let Some(others) = repo_part.worktrees.as_mut() {
            others.cursor = self.mint_cursor(mcp_status::CursorEntry::Worktrees {
                repo_id: repo.repo_id.clone(),
                after: None,
            })?;
        }
        status.repo = Some(repo_part);
        Ok(status)
    }

    /// `mcp.conflicts` (US-MCP-016): the pairs the predictor published for the caller's
    /// worktree, or for its repo, read from the published state only. The checks go in the order
    /// of `mcp.status`: identity, scope, allowlist, availability, cursor. Every refusal before
    /// the answer carries no data of any repo.
    fn mcp_conflicts(
        &self,
        params: methods::McpConflictsParams,
    ) -> Result<methods::McpConflicts, ErrorObject> {
        use gitraptor_api::mcp_view::{MCP_BYTES_PER_TOKEN, MCP_FIT_BYTES, MCP_PAGE_TOKENS};
        use methods::{McpConflictsScope, McpScopeReason};

        self.resolve()?;
        let cwd =
            process_cwd(self.peer.pid).and_then(|p| gitraptor_git::paths::canonicalize(&p).ok());
        self.resolve()?;
        let (_, shared) = self.ctx.bus.snapshot();
        let last = self.mcp_last.lock().ok().and_then(|last| last.clone());
        let (r, located) =
            match mcp_conflicts::locate_conflicts(cwd.as_deref(), &shared.repos, last.as_ref()) {
                mcp_conflicts::ConflictsLocated::Outside => {
                    return Err(scope_refused(ScopeError::NotObserved));
                }
                mcp_conflicts::ConflictsLocated::Missing { repo } => (repo, None),
                mcp_conflicts::ConflictsLocated::RepoOnly { repo } => (repo, Some(None)),
                mcp_conflicts::ConflictsLocated::Worktree { repo, worktree } => {
                    (repo, Some(Some(worktree)))
                }
            };
        let repo = shared
            .repos
            .get(r)
            .ok_or_else(|| scope_refused(ScopeError::NotObserved))?;
        let allowed = crate::timemachine::protected::McpAllowlist::allows(
            self.ctx.mcp_repos.as_ref(),
            &repo.repo_id,
        );
        // The allowlist answers before anything is read from the disk for this repo.
        if !allowed {
            return Err(scope_refused(ScopeError::NotAllowlisted));
        }
        let Some(located) = located else {
            return Err(mcp_unavailable(true, McpUnavailable::WorktreeMissing));
        };
        let worktree = match located {
            Some(w) => {
                let worktree = repo
                    .worktrees
                    .get(w)
                    .ok_or_else(|| scope_refused(ScopeError::NotObserved))?;
                let facts = mcp_status::facts(repo, w, &crate::observe::home_folders());
                // Remembered as `mcp.status` does: once admitted, or refused for availability,
                // never for the allowlist.
                match mcp_status::admit(allowed, repo, w, &facts) {
                    Err(mcp_status::Refusal::NotAllowlisted) => {
                        return Err(scope_refused(ScopeError::NotAllowlisted));
                    }
                    Err(mcp_status::Refusal::Unavailable(reason)) => {
                        self.remember_scope(repo, worktree);
                        return Err(mcp_unavailable(true, reason));
                    }
                    Ok(()) => {
                        self.remember_scope(repo, worktree);
                        Some(worktree)
                    }
                }
            }
            None => {
                if repo.state == gitraptor_api::messages::RepoStateView::Unavailable {
                    return Err(mcp_unavailable(true, McpUnavailable::RepoUnreadable));
                }
                if mcp_status::owned_by_me(&[Path::new(repo.path.raw())]) == Some(false) {
                    return Err(mcp_unavailable(true, McpUnavailable::OtherOwner));
                }
                None
            }
        };
        let own_root = worktree.map(|w| PathBuf::from(w.path.raw()));
        let (scope, root, after) = match params.cursor.as_deref() {
            Some(cursor) => match self.cursor_entry(cursor, &repo.repo_id)? {
                // A worktree cursor belongs to the worktree it was handed out in: from any
                // other it does not exist.
                mcp_status::CursorEntry::Conflicts {
                    scope, root, after, ..
                } if scope == McpConflictsScope::Repo || root == own_root => {
                    (scope, root, Some(after))
                }
                _ => return Err(ErrorObject::new(code::NOT_FOUND, "cursor not found")),
            },
            None => {
                let scope = match own_root {
                    Some(_) => params.scope.unwrap_or_default(),
                    None => McpConflictsScope::Repo,
                };
                let root = own_root
                    .clone()
                    .filter(|_| scope == McpConflictsScope::Worktree);
                (scope, root, None)
            }
        };

        let store = &self.ctx.prediction;
        let details = crate::predict::store::predict_read(store, &repo.repo_id, root.as_deref());
        let page = mcp_conflicts::page(
            &details,
            root.as_deref(),
            repo.base.name.as_ref(),
            after.as_ref(),
            now_ms(),
        );
        let (keys, pairs): (Vec<_>, Vec<_>) = page.pairs.into_iter().unzip();
        let mut answer = methods::McpConflicts {
            repo_id: repo.repo_id.clone(),
            repo_state: repo.state,
            worktree: worktree.map(|w| mcp_status::worktree_name(w.path.raw())),
            scope,
            reason: own_root
                .is_none()
                .then_some(McpScopeReason::CallerWorktreeUnknown),
            limits: gitraptor_api::prediction::LimitCode::ALL.to_vec(),
            unpublished: !store.active() || !store.published(&repo.repo_id),
            counts: page.counts,
            pairs,
            truncated: page.more,
            cursor: None,
        };
        gitraptor_api::mcp_view::fit_conflicts(
            &mut answer,
            MCP_PAGE_TOKENS * MCP_BYTES_PER_TOKEN,
            MCP_FIT_BYTES,
        );
        // Where the next page starts: after the last pair kept, whether the cut or the page
        // bound stopped it.
        let next = mcp_conflicts::next_key(&keys, answer.pairs.len(), page.more);
        answer.cursor = match next {
            Some(after) => Some(self.mint_cursor(mcp_status::CursorEntry::Conflicts {
                repo_id: repo.repo_id.clone(),
                scope,
                root,
                after,
            })?),
            None => None,
        };
        answer.truncated = answer.cursor.is_some();
        Ok(answer)
    }

    /// Remembers the scope an `mcp.status` was served for (see `mcp_last`).
    fn remember_scope(
        &self,
        repo: &gitraptor_api::messages::RepoView,
        worktree: &gitraptor_api::messages::WorktreeView,
    ) {
        if let Ok(mut last) = self.mcp_last.lock() {
            *last = Some((repo.repo_id.clone(), PathBuf::from(worktree.path.raw())));
        }
    }

    /// A new cursor of this connection for `entry`.
    fn mint_cursor(&self, entry: mcp_status::CursorEntry) -> Result<String, ErrorObject> {
        self.mcp_cursors
            .lock()
            .ok()
            .and_then(|mut table| table.mint(entry))
            .ok_or_else(|| ErrorObject::new(code::INTERNAL, "cursor unavailable"))
    }

    /// The entry of `cursor` in this connection's table, for a caller in `repo_id`. A cursor
    /// without the form of one is a bad parameter; one this connection was never given, or for
    /// another repo, does not exist (S-08).
    fn cursor_entry(
        &self,
        cursor: &str,
        repo_id: &str,
    ) -> Result<mcp_status::CursorEntry, ErrorObject> {
        if !methods::valid_cursor(cursor) {
            return Err(ErrorObject::new(code::INVALID_PARAMS, "invalid cursor"));
        }
        let table = self
            .mcp_cursors
            .lock()
            .map_err(|_| ErrorObject::new(code::INTERNAL, "cursor unavailable"))?;
        table
            .get(cursor)
            .filter(|entry| entry.repo_id() == repo_id)
            .cloned()
            .ok_or_else(|| ErrorObject::new(code::NOT_FOUND, "cursor not found"))
    }

    /// The page of the other worktrees after `after`, cut to fit and with its real cursors.
    fn mcp_worktrees_page(
        &self,
        status: &mut methods::McpStatus,
        repo: &gitraptor_api::messages::RepoView,
        w: usize,
        context: &crate::daemon::McpContext,
        after: Option<&Path>,
    ) -> Result<(), ErrorObject> {
        status.page = Some(mcp_status::worktrees_page(repo, w, context, after));
        let listed = mcp_status::page_indexes(repo, w, after);
        gitraptor_api::mcp_view::fit_page(status, gitraptor_api::mcp_view::MCP_FIT_BYTES);
        let root_of = |i: &usize| repo.worktrees.get(*i).map(|v| PathBuf::from(v.path.raw()));
        let Some(page) = status.page.as_mut() else {
            return Ok(());
        };
        if !self.has(methods::CAP_OBSERVATION_WORKTREE_ORIGIN.name) {
            for item in &mut page.worktrees {
                item.origin = None;
            }
        }
        for (item, root) in page.worktrees.iter_mut().zip(listed.iter().map(root_of)) {
            if let (Some(changes), Some(root)) = (item.state.changes.as_mut(), root) {
                changes.cursor = self.mint_cursor(mcp_status::CursorEntry::Paths {
                    repo_id: repo.repo_id.clone(),
                    root,
                    after: None,
                })?;
            }
        }
        if page.truncated {
            // Where the page stopped: the last worktree it kept, or where it started.
            let stopped = page
                .worktrees
                .len()
                .checked_sub(1)
                .and_then(|last| listed.get(last))
                .and_then(root_of)
                .or_else(|| after.map(Path::to_path_buf));
            page.cursor = Some(self.mint_cursor(mcp_status::CursorEntry::Worktrees {
                repo_id: repo.repo_id.clone(),
                after: stopped,
            })?);
        }
        Ok(())
    }

    /// The page of paths of the worktree at `root` after `after`: the worktree is read again,
    /// because the published list is cut. The worktree must be one of the repo and readable.
    /// `scope` is `(root, own)`, `own` being the caller's worktree: only when that one cannot be
    /// read the caller is told so; a cursor to another worktree that is gone is a cursor that no
    /// longer exists.
    fn mcp_paths_page(
        &self,
        status: &mut methods::McpStatus,
        repo: &gitraptor_api::messages::RepoView,
        scope: (&Path, &Path),
        after: Option<String>,
        homes: &[PathBuf],
    ) -> Result<(), ErrorObject> {
        let (root, own) = scope;
        let not_found = || ErrorObject::new(code::NOT_FOUND, "cursor not found");
        let refuse = |reason: McpUnavailable| {
            if root == own {
                mcp_unavailable(true, reason)
            } else {
                not_found()
            }
        };
        let index = repo
            .worktrees
            .iter()
            .position(|v| Path::new(v.path.raw()) == root)
            .ok_or_else(not_found)?;
        let facts = mcp_status::facts(repo, index, homes);
        mcp_status::availability(repo, index, &facts).map_err(refuse)?;
        let view = repo.worktrees.get(index);
        let main = view.is_some_and(|v| v.main);
        let admin = view.and_then(|v| v.admin_name.as_ref()).map(|n| n.raw());
        let common = Path::new(repo.path.raw());
        let read = crate::observe::all_changes(common, root, main, admin);
        let (counts, changes) = read.map_err(|err| {
            refuse(match err {
                gitraptor_git::ReadError::Untrusted(_) => McpUnavailable::WorktreeUntrusted,
                _ if !root.exists() => McpUnavailable::WorktreeMissing,
                _ => McpUnavailable::RepoUnreadable,
            })
        })?;
        let name = mcp_status::worktree_name(&root.to_string_lossy());
        status.page = Some(mcp_status::paths_page(
            name,
            counts,
            &changes,
            after.as_deref(),
        ));
        gitraptor_api::mcp_view::fit_page(status, gitraptor_api::mcp_view::MCP_FIT_BYTES);
        let Some(page) = status.page.as_mut() else {
            return Ok(());
        };
        if page.truncated {
            let stopped = page.paths.last().map(|p| p.raw().to_owned()).or(after);
            page.cursor = Some(self.mint_cursor(mcp_status::CursorEntry::Paths {
                repo_id: repo.repo_id.clone(),
                root: root.to_path_buf(),
                after: stopped,
            })?);
        }
        Ok(())
    }

    /// `registration.register` (US-GRP-009, ADR-GRP-005 § 6.6). Not
    /// reserved: whoever passes the checks of the reserved commands is the
    /// developer and names the worktree; anyone else, and every MCP
    /// connection, is an agent registering itself in the worktree of its
    /// working folder, as the agent it is. Its refusals for naming another
    /// worktree or another agent are audited.
    fn registration_register(
        &self,
        spec: &MethodSpec,
        request: &Request,
    ) -> Result<RegistrationRegisterResult, ErrorObject> {
        let params: RegistrationRegisterParams = request.params()?;
        let agent = declared_agent(&params.agent)?;
        let named = params
            .worktree
            .as_deref()
            .map(validate::client_path)
            .transpose()
            .map_err(invalid)?;
        let verdict = (!self.is_mcp()).then(|| check_reserved(self.peer, &self.ctx.checks()));
        if verdict.as_ref().is_some_and(|v| v.refused.is_none()) {
            let folder = named
                .or_else(|| process_cwd(self.peer.pid))
                .ok_or_else(|| registration_rejected(RegistrationRejection::NoWorkingFolder))?;
            return self
                .ctx
                .control
                .register(RegisterRequest {
                    agent,
                    folder,
                    named: None,
                    author: Author::Developer,
                    caller_session: None,
                })
                .map_err(registration_error);
        }
        let verdict = verdict.unwrap_or_else(|| Verdict {
            client: self.identity_without_walk(),
            chain: Vec::new(),
            refused: Some(RefusalReason::NotAvailableToMcp),
        });
        let refuse = |reason: RefusalReason, rejection: RegistrationRejection| {
            self.audit(
                spec.name,
                None,
                AuditOutcome::Rejected,
                Some(reason),
                &verdict.client,
                &verdict.chain,
            )?;
            Err(registration_rejected(rejection))
        };
        // An agent declares the agent it is (M7): Claude Code only from a
        // detected Claude Code session, and such a session not as another.
        let who = self.resolve()?.who;
        let caller_session = match &who.requester {
            Requester::Agent { session_id, .. } => Some(session_id.clone()),
            Requester::Unattributed => None,
        };
        let caller_is_claude = matches!(
            who.actor,
            gitraptor_api::Actor::Agent {
                kind: gitraptor_api::AgentKind::ClaudeCode,
                ..
            }
        );
        if caller_is_claude != (agent.kind == AgentKind::ClaudeCode) {
            return refuse(
                RefusalReason::AgentMismatch,
                RegistrationRejection::AgentMismatch,
            );
        }
        let folder = process_cwd(self.peer.pid)
            .ok_or_else(|| registration_rejected(RegistrationRejection::NoWorkingFolder))?;
        match self.ctx.control.register(RegisterRequest {
            agent,
            folder,
            named,
            author: Author::Agent,
            caller_session,
        }) {
            Err(RegistrationError::Rejected(RegistrationRejection::WorktreeMismatch)) => refuse(
                RefusalReason::WorktreeMismatch,
                RegistrationRejection::WorktreeMismatch,
            ),
            other => other.map_err(registration_error),
        }
    }

    /// `registration.withdraw` (US-GRP-009): a reserved command. An agent
    /// withdrawing its own registration is `unregister_agent` of US-MCP-006.
    fn registration_withdraw(
        &self,
        spec: &MethodSpec,
        request: &Request,
    ) -> Result<RegistrationWithdrawResult, ErrorObject> {
        let params: RegistrationWithdrawParams = request.params()?;
        let agent = declared_agent(&params.agent)?;
        let folder = validate::client_path(&params.worktree).map_err(invalid)?;
        self.reserved(spec, None)?;
        self.ctx
            .control
            .withdraw(WithdrawRequest { agent, folder })
            .map_err(registration_error)
    }

    /// `attribution.correct`: a reserved command. The parameters are validated first, then who
    /// asks (an agent is refused and audited), and only then the loop is asked.
    fn attribution_correct(
        &self,
        spec: &MethodSpec,
        request: &Request,
    ) -> Result<AttributionChangeResult, ErrorObject> {
        let params: AttributionCorrectParams = request.params()?;
        let agent = declared_agent(&params.agent)?;
        let folder = validate::client_path(&params.worktree).map_err(invalid)?;
        let session_id = checked_session_id(params.session_id)?;
        self.reserved(spec, None)?;
        self.ctx
            .control
            .correct(CorrectRequest {
                agent,
                folder,
                session_id,
            })
            .map_err(attribution_error)
    }

    /// `attribution.withdraw-correction`: a reserved command, like `attribution.correct`.
    fn attribution_withdraw(
        &self,
        spec: &MethodSpec,
        request: &Request,
    ) -> Result<AttributionChangeResult, ErrorObject> {
        let params: AttributionWithdrawParams = request.params()?;
        let folder = validate::client_path(&params.worktree).map_err(invalid)?;
        let session_id = checked_session_id(params.session_id)?;
        self.reserved(spec, None)?;
        self.ctx
            .control
            .withdraw_correction(WithdrawCorrectionRequest { folder, session_id })
            .map_err(attribution_error)
    }

    /// The kept temporary entries still there, for a connection with
    /// `timemachine.kept-temps` (DS-TS-TMC-003, Enmienda T2).
    fn kept_temps(&self, repos: &mut [gitraptor_api::messages::RepoView]) {
        if let Some(deps) = &self.ctx.tm_engine
            && self.has(methods::CAP_TM_KEPT_TEMPS.name)
        {
            crate::timemachine::kept::refresh_kept_temps(&deps.repos, repos);
        }
    }

    fn snapshot(&self) -> serde_json::Value {
        let (seq, shared) = self.ctx.bus.snapshot();
        let run_id = self.ctx.bus.run_id().to_owned();
        match self.profile {
            ConnectionProfile::Full => {
                let mut snapshot = Snapshot {
                    run_id,
                    seq,
                    engine: shared.engine,
                    daemon: self.ctx.daemon.clone(),
                    repos: shared.repos,
                };
                if !self.has(methods::CAP_SCOPE_ACTIVITY.name) {
                    snapshot
                        .repos
                        .iter_mut()
                        .for_each(gitraptor_api::messages::RepoView::without_activity);
                }
                if !self.has(methods::CAP_OBSERVATION_TIERS.name) {
                    snapshot
                        .repos
                        .iter_mut()
                        .for_each(gitraptor_api::messages::RepoView::without_tier);
                }
                shape_special_states(
                    self.has(methods::CAP_OBSERVATION_SPECIAL_STATES.name),
                    &mut snapshot.repos,
                );
                shape_change_attribution(
                    self.has(methods::CAP_OBSERVATION_CHANGE_ATTRIBUTION.name),
                    &mut snapshot.repos,
                );
                shape_worktree_origin(
                    self.has(methods::CAP_OBSERVATION_WORKTREE_ORIGIN.name),
                    &mut snapshot.repos,
                );
                self.kept_temps(&mut snapshot.repos);
                // The ahead/behind as of now (US-GRP-012, D5).
                crate::observe::refresh_divergence(
                    &mut snapshot.repos,
                    &shared.divergence,
                    &self.ctx.divergence,
                );
                // Under the message limit: past the budget the lists go and
                // the counts stay (US-GRP-001).
                if serde_json::to_vec(&snapshot).map_or(0, |v| v.len()) > CHANGE_LIST_BUDGET {
                    for repo in &mut snapshot.repos {
                        crate::observe::without_change_lists(&mut repo.worktrees);
                    }
                }
                serde_json::to_value(snapshot)
            }
            ConnectionProfile::Mcp => {
                // The same scope as `mcp.status`: the deepest observed
                // worktree of the canonical cwd, and outside the allowlist
                // not even its key (US-MCP-003).
                let caller_repo = process_cwd(self.peer.pid)
                    .and_then(|cwd| gitraptor_git::paths::canonicalize(&cwd).ok())
                    .and_then(|cwd| super::mcp_scope::locate(&cwd, &shared.repos))
                    .map(|(r, _)| &shared.repos[r])
                    .filter(|r| {
                        crate::timemachine::protected::McpAllowlist::allows(
                            self.ctx.mcp_repos.as_ref(),
                            &r.repo_id,
                        )
                    })
                    .map(|r| McpRepoView {
                        repo_id: r.repo_id.clone(),
                        state: r.state,
                    });
                serde_json::to_value(McpSnapshot {
                    run_id,
                    seq,
                    engine_state: shared.engine.state,
                    caller_repo,
                })
            }
        }
        .unwrap_or(serde_json::Value::Null)
    }

    /// `scope.snapshot` (N1, N3): one scope with its own sequence, read
    /// under the lock events are published with.
    fn scope_snapshot(&self, params: ScopeSnapshotParams) -> Result<ScopeSnapshot, ErrorObject> {
        valid_scope(&params.scope)?;
        self.wake_scope(&params.scope);
        // The predictor's part is read under the same lock as the rest, so its `rev`s and
        // attention never run ahead of the scope sequence (S9).
        let store = &self.ctx.prediction;
        let with_pairs = self.prediction_pairs() && store.active();
        let (scope_seq, shared, mut attention, pairs) = self
            .ctx
            .bus
            .scope_read(&params.scope, |seq, engine| {
                let (attention, pairs) = match &params.scope {
                    Scope::Global => (
                        engine
                            .repos
                            .iter()
                            .map(|r| (r.repo_id.clone(), store.attention(&r.repo_id)))
                            .collect::<HashMap<_, _>>(),
                        None,
                    ),
                    Scope::Repo { repo_id } => {
                        (HashMap::new(), with_pairs.then(|| store.summaries(repo_id)))
                    }
                };
                (seq, engine.clone(), attention, pairs)
            })
            .ok_or_else(not_found_id)?;
        let run_id = self.ctx.bus.run_id().to_owned();
        let tiers = self.has(methods::CAP_OBSERVATION_TIERS.name);
        Ok(match params.scope {
            Scope::Global => ScopeSnapshot::Global(GlobalSnapshot {
                run_id,
                scope_seq,
                engine: shared.engine,
                daemon: self.ctx.daemon.clone(),
                autostart: match &self.ctx.config.autostart {
                    Some(a) if a.is_registered() => AutostartView::Registered,
                    Some(_) => AutostartView::NotRegistered,
                    None => AutostartView::Unknown,
                },
                repos: shared
                    .repos
                    .into_iter()
                    .map(|r| RepoSummaryView {
                        // The predictor publishes the conflicts; Guardrails and
                        // US-GRP-005 the rest: until then "not available".
                        attention: attention
                            .remove(&r.repo_id)
                            .unwrap_or_else(AttentionView::unpublished),
                        repo_id: r.repo_id,
                        state: r.state,
                        path: r.path,
                        tier: r.tier.filter(|_| tiers),
                    })
                    .collect(),
            }),
            Scope::Repo { repo_id } => {
                let mut repos: Vec<_> = shared
                    .repos
                    .into_iter()
                    .filter(|r| r.repo_id == repo_id)
                    .collect();
                crate::observe::refresh_divergence(
                    &mut repos,
                    &shared.divergence,
                    &self.ctx.divergence,
                );
                let mut repo = repos.pop().ok_or_else(not_found_id)?;
                if !self.has(methods::CAP_SCOPE_ACTIVITY.name) {
                    repo.without_activity();
                }
                if !self.has(methods::CAP_OBSERVATION_TIERS.name) {
                    repo.without_tier();
                }
                shape_special_states(
                    self.has(methods::CAP_OBSERVATION_SPECIAL_STATES.name),
                    std::slice::from_mut(&mut repo),
                );
                shape_change_attribution(
                    self.has(methods::CAP_OBSERVATION_CHANGE_ATTRIBUTION.name),
                    std::slice::from_mut(&mut repo),
                );
                shape_worktree_origin(
                    self.has(methods::CAP_OBSERVATION_WORKTREE_ORIGIN.name),
                    std::slice::from_mut(&mut repo),
                );
                self.kept_temps(std::slice::from_mut(&mut repo));
                if serde_json::to_vec(&repo).map_or(0, |v| v.len()) > CHANGE_LIST_BUDGET {
                    crate::observe::without_change_lists(&mut repo.worktrees);
                }
                if let Some(pairs) = pairs {
                    // What the rest of the view leaves of the frame, with room for the envelope.
                    let used = serde_json::to_vec(&repo).map_or(usize::MAX, |v| v.len());
                    let budget = MAX_MESSAGE_BYTES.saturating_sub(used.saturating_add(4096));
                    repo.prediction = Some(prediction::fit_summary(pairs, budget));
                }
                ScopeSnapshot::Repo(RepoSnapshot {
                    run_id,
                    scope_seq,
                    repo,
                })
            }
        })
    }

    /// `scope.subscribe` (N1, N2). Counts against the subscriptions of the
    /// connection and shares their ids with `events.subscribe`.
    fn scope_subscribe(
        &mut self,
        params: ScopeSubscribeParams,
    ) -> Result<ScopeSubscribeResult, ErrorObject> {
        valid_scope(&params.scope)?;
        self.wake_scope(&params.scope);
        if self.subscriptions.len() >= self.ctx.config.limits.subscriptions_per_connection {
            return Err(ErrorObject::new(
                code::LIMIT_REACHED,
                "too many subscriptions",
            ));
        }
        let id = self.next_subscription;
        match self.ctx.bus.subscribe_scope(
            &self.outbox,
            id,
            &params.scope,
            params.from_seq,
            params.run_id.as_deref(),
        ) {
            Subscribed::From(from_seq) => {
                self.next_subscription += 1;
                self.subscriptions.push(id);
                Ok(ScopeSubscribeResult {
                    subscription: id,
                    scope: params.scope,
                    from_seq,
                })
            }
            Subscribed::Resync => Err(ErrorObject::new(
                code::RESYNC_REQUIRED,
                "take a new snapshot of the scope and subscribe again",
            )),
            Subscribed::UnknownScope => Err(not_found_id()),
        }
    }

    /// `repo.locate` (N4): lexical checks before touching the file system,
    /// then the canonical path against the observed worktrees; the deepest
    /// root wins (a linked worktree inside the main one). Anything else is
    /// "not found", whether the path exists or not.
    /// A client that opens one repo (the TUI there, `raptor status` inside
    /// it) wakes it if it is dormant (TS-GRP-006, N4); the fleet does not.
    fn wake_scope(&self, scope: &Scope) {
        if let Scope::Repo { repo_id } = scope {
            self.ctx
                .control
                .wake(repo_id, crate::watch::WakeCause::Sentinel);
        }
    }

    fn repo_locate(&self, params: RepoLocateParams) -> Result<RepoLocateResult, ErrorObject> {
        let path = validate::client_path(&params.path).map_err(invalid)?;
        // The form of the observed worktree roots (on Windows, the drive form).
        let canonical = gitraptor_git::paths::canonicalize(&path).map_err(|_| not_found_id())?;
        let (_, shared) = self.ctx.bus.snapshot();
        shared
            .repos
            .iter()
            .flat_map(|r| r.worktrees.iter().map(move |w| (r, w)))
            .filter(|(_, w)| canonical.starts_with(w.path.raw()))
            .max_by_key(|(_, w)| w.path.raw().len())
            .map(|(r, w)| RepoLocateResult {
                repo_id: r.repo_id.clone(),
                worktree: w.path.clone(),
            })
            .ok_or_else(not_found_id)
    }

    fn subscribe(&mut self, params: SubscribeParams) -> Result<SubscribeResult, ErrorObject> {
        if self.subscriptions.len() >= self.ctx.config.limits.subscriptions_per_connection {
            return Err(ErrorObject::new(
                code::LIMIT_REACHED,
                "too many subscriptions",
            ));
        }
        let id = self.next_subscription;
        self.next_subscription += 1;
        match self.ctx.bus.subscribe(
            &self.outbox,
            id,
            params.from_seq,
            params.run_id.as_deref(),
            self.profile == ConnectionProfile::Mcp,
        ) {
            Subscribed::From(from_seq) => {
                self.subscriptions.push(id);
                Ok(SubscribeResult {
                    subscription: id,
                    from_seq,
                })
            }
            Subscribed::Resync => Err(ErrorObject::new(
                code::RESYNC_REQUIRED,
                "take a new snapshot and subscribe again",
            )),
            Subscribed::UnknownScope => Err(not_found_id()),
        }
    }

    fn unsubscribe(&mut self, params: UnsubscribeParams) -> Result<bool, ErrorObject> {
        self.subscriptions.retain(|s| *s != params.subscription);
        Ok(self.ctx.bus.unsubscribe(&self.outbox, params.subscription))
    }

    /// `events.history` (US-GRP-002): one page of a repo's Git events.
    fn events_history(
        &self,
        params: EventsHistoryParams,
    ) -> Result<EventsHistoryResult, ErrorObject> {
        if !valid_repo_id(&params.repo_id) {
            return Err(ErrorObject::new(code::INVALID_PARAMS, "invalid repo_id"));
        }
        if params
            .worktree
            .as_ref()
            .is_some_and(|w| w.is_empty() || w.len() > 4096 || w.contains('\0'))
        {
            return Err(ErrorObject::new(code::INVALID_PARAMS, "invalid worktree"));
        }
        let before_reset = !self.has(methods::CAP_GIT_RESET.name);
        let without_authorship = !self.authorship_events();
        self.ctx
            .control
            .event_history(params)
            .map(|mut events| {
                // Names and emails only with `events.authorship` (US-GRD-019).
                if without_authorship {
                    events = events
                        .into_iter()
                        .map(gitraptor_api::messages::GitEventView::without_authorship)
                        .collect();
                }
                // A client without the capability (older than protocol 8)
                // cannot read `reset` (US-TMC-004).
                if before_reset {
                    events.retain(|e| e.kind != gitraptor_api::messages::GitEventKind::Reset);
                }
                EventsHistoryResult { events }
            })
            .map_err(repo_command_error)
    }

    /// `events.gaps` (US-GRP-005): one page of the observation gaps of a repo.
    fn events_gaps(
        &self,
        mut params: methods::EventsGapsParams,
    ) -> Result<methods::EventsGapsResult, ErrorObject> {
        if !valid_repo_id(&params.repo_id) {
            return Err(ErrorObject::new(code::INVALID_PARAMS, "invalid repo_id"));
        }
        let max = methods::MAX_GAPS_PAGE;
        params.limit = Some(params.limit.unwrap_or(max).clamp(1, max));
        self.ctx
            .control
            .gap_history(params)
            .map(|gaps| methods::EventsGapsResult { gaps })
            .map_err(repo_command_error)
    }

    /// `sessions.list` (US-GRP-007): the agent sessions of the observed
    /// repos.
    fn sessions_list(
        &self,
        params: gitraptor_api::messages::SessionsListParams,
    ) -> Result<gitraptor_api::messages::SessionsListResult, ErrorObject> {
        if params.repo_id.as_ref().is_some_and(|id| !valid_repo_id(id)) {
            return Err(ErrorObject::new(code::INVALID_PARAMS, "invalid repo_id"));
        }
        self.ctx
            .control
            .sessions_list(params)
            .map(|(detection_available, mut sessions)| {
                if !self.has(methods::CAP_SESSIONS_WORKTREE_REMOVED.name) {
                    sessions
                        .iter_mut()
                        .for_each(gitraptor_api::messages::SessionView::without_worktree_removed);
                }
                gitraptor_api::messages::SessionsListResult {
                    detection_available,
                    sessions,
                }
            })
            .map_err(repo_command_error)
    }

    fn audit_list(&self, params: AuditListParams) -> Result<AuditListResult, ErrorObject> {
        let limit = params.limit.unwrap_or(100).min(MAX_AUDIT_PAGE);
        // Without `audit.outcomes` the profile hands over only the rows this client reads,
        // before the limit: a page is full while rows remain (L-01 of #209).
        let legacy_only = !self.audit_outcomes();
        let mut after = params.after_id.unwrap_or(0);
        let mut entries = Vec::new();
        // A row that cannot be read (corrupt) is skipped; the page is filled from the next ones.
        let mut filled = false;
        for _ in 0..MAX_AUDIT_READS {
            let want = limit - entries.len() as u32;
            let rows = self
                .ctx
                .control
                .audit_list(after, want, legacy_only)
                .ok_or_else(|| ErrorObject::new(code::INTERNAL, "audit unavailable"))?;
            let end = rows.len() < want as usize;
            for (id, row) in rows {
                after = id;
                match audit_view::audit_entry(id, &row) {
                    // An outcome an older client cannot decode is left out, like the outcomes
                    // of a client without `audit.outcomes`.
                    Some(entry)
                        if entry.outcome == gitraptor_api::messages::AuditOutcome::Changed
                            && !self.team_confirm_outcomes() => {}
                    Some(entry)
                        if entry.outcome == gitraptor_api::messages::AuditOutcome::Used
                            && !self.exception_outcomes() => {}
                    Some(entry) => entries.push(entry),
                    None => self
                        .ctx
                        .logger
                        .warn("audit_row_unreadable", &[("row", id.into())]),
                }
            }
            if end || entries.len() as u32 >= limit {
                filled = true;
                break;
            }
        }
        // Out of reads with rows left: a short page would read as the end of the audit.
        if !filled {
            return Err(ErrorObject::new(code::INTERNAL, "audit unreadable"));
        }
        Ok(AuditListResult { entries })
    }

    /// `daemon.replace`: accepted without the reserved checks only from the
    /// file that now sits at the daemon's launch path, if that file changed
    /// since the daemon started (an upgrade). Anything else is a reserved
    /// stop (SEC-13).
    fn replace(&mut self, request: &Request) -> After {
        let result = request.params::<ReplaceParams>().and_then(|params| {
            // From protocol 9 the number no longer grows with each feature:
            // an upgrade of the same protocol replaces the daemon too, but
            // only from the installed binary (ADR-GRP-016 § 1, SEC-13).
            let same = params.protocol == self.ctx.config.protocol
                && params.protocol >= CAPABILITIES_PROTOCOL;
            if params.protocol < self.ctx.config.protocol
                || (params.protocol == self.ctx.config.protocol && !same)
            {
                return Err(ErrorObject::new(
                    code::INVALID_PARAMS,
                    "only a newer protocol replaces the daemon",
                ));
            }
            let installed = self.is_installed_replacement();
            if same && !installed {
                return Err(ErrorObject::new(
                    code::INVALID_PARAMS,
                    "only the installed binary replaces a daemon of its protocol",
                ));
            }
            if installed {
                self.audit(
                    methods::DAEMON_REPLACE,
                    None,
                    AuditOutcome::Accepted,
                    None,
                    &self.identity_without_walk(),
                    &[],
                )?;
                Ok(true)
            } else {
                self.reserved(&REPLACE_AS_STOP, None).map(|()| false)
            }
        });
        match result {
            Ok(installed) => self.stop_after(request, Ok(()), |requested_by| {
                if installed {
                    StopCause::Replace {
                        requested_by,
                        protocol: self.ctx.config.protocol,
                    }
                } else {
                    StopCause::StopCommand { requested_by }
                }
            }),
            Err(error) => {
                self.reply::<()>(&request.id, Err(error));
                if self.phase == Phase::Ready {
                    After::Continue
                } else {
                    After::Close
                }
            }
        }
    }

    fn is_installed_replacement(&self) -> bool {
        let launch = &self.ctx.launch;
        let Some(now) = file_id(&launch.path) else {
            return false;
        };
        if launch.file == Some(now) {
            return false;
        }
        match self.ctx.procs.read(self.peer.pid) {
            Ok(info) if info.start_us == self.peer.start_us => info
                .exe
                .as_deref()
                .and_then(file_id)
                .is_some_and(|caller| caller == now),
            _ => false,
        }
    }

    /// Answers an accepted stop, then asks the daemon loop to stop: the
    /// answer is written before the connections close.
    fn stop_after(
        &mut self,
        request: &Request,
        result: Result<(), ErrorObject>,
        cause: impl FnOnce(String) -> StopCause,
    ) -> After {
        match result {
            Ok(()) => {
                self.reply(&request.id, Ok(StopResult { stopping: true }));
                let requested_by = format!("client:{}:{}", self.peer.pid, self.peer.start_us);
                self.ctx.control.request(cause(requested_by));
                After::Close
            }
            Err(error) => {
                self.reply::<()>(&request.id, Err(error));
                After::Continue
            }
        }
    }

    fn identity_without_walk(&self) -> ClientIdentity {
        ClientIdentity {
            pid: self.peer.pid,
            start_us: self.peer.start_us,
            exe: self
                .info
                .as_ref()
                .and_then(|i| i.exe.as_deref())
                .map(|p| Untrusted::from_os(p.as_os_str())),
            agent_ancestor: false,
            daemon_descendant: false,
            controlling_terminal: self.info.as_ref().is_some_and(|i| i.controlling_terminal),
            chain_truncated: false,
        }
    }

    /// ADR-GRP-005 § 6: the daemon decides, audits every attempt and only
    /// then answers. A command whose audit cannot be written does not run.
    fn reserved(&self, spec: &MethodSpec, repo_id: Option<String>) -> Result<(), ErrorObject> {
        let verdict = if self.is_mcp_client() {
            Verdict {
                client: self.identity_without_walk(),
                chain: Vec::new(),
                refused: Some(RefusalReason::NotAvailableToMcp),
            }
        } else {
            check_reserved(self.peer, &self.ctx.checks())
        };
        let outcome = match (verdict.refused, spec.implemented_by) {
            (Some(_), _) => AuditOutcome::Rejected,
            (None, Some(_)) => AuditOutcome::NotImplemented,
            (None, None) => AuditOutcome::Accepted,
        };
        self.audit(
            spec.name,
            repo_id,
            outcome,
            verdict.refused,
            &verdict.client,
            &verdict.chain,
        )?;
        if let Some(reason) = verdict.refused {
            return Err(
                ErrorObject::new(code::RESERVED_REFUSED, "reserved to the developer")
                    .with_data(RefusedData { reason }),
            );
        }
        if let Some(story) = spec.implemented_by {
            return Err(
                ErrorObject::new(code::NOT_IMPLEMENTED, "not implemented yet")
                    .with_data(serde_json::json!({ "implemented_by": story })),
            );
        }
        Ok(())
    }

    /// [`Self::reserved`] for a call without effect: the same refusal, audited, but an accepted
    /// call leaves no audit row.
    fn reserved_quiet(&self, spec: &MethodSpec) -> Result<(), ErrorObject> {
        let refused = self.is_mcp_client()
            || check_reserved(self.peer, &self.ctx.checks())
                .refused
                .is_some();
        if refused {
            return self.reserved(spec, None);
        }
        Ok(())
    }

    fn audit(
        &self,
        operation: &'static str,
        repo_id: Option<String>,
        outcome: AuditOutcome,
        reason: Option<RefusalReason>,
        client: &ClientIdentity,
        chain: &[ChainLink],
    ) -> Result<(), ErrorObject> {
        let row = AuditRow {
            at_ms: now_ms(),
            operation: operation.to_owned(),
            repo_id,
            outcome: enum_text(&outcome),
            reason: reason.map(|r| enum_text(&r)),
            client: serde_json::to_string(client).unwrap_or_default(),
            chain: serde_json::to_string(chain).unwrap_or_default(),
        };
        let mut fields = vec![
            ("op", Field::Text(operation)),
            ("outcome", Field::Text(outcome_text(outcome))),
        ];
        if let Some(reason) = reason {
            fields.push(("reason", Field::Text(reason_text(reason))));
        }
        let Some(id) = self.ctx.control.audit(row.clone()) else {
            self.ctx.logger.error("reserved_audit_failed", &fields);
            return Err(ErrorObject::new(code::INTERNAL, "audit unavailable"));
        };
        self.ctx.logger.info("reserved_command", &fields);
        if let Some(entry) = audit_view::audit_entry(id, &row) {
            self.ctx.bus.publish(RESERVED_AUDIT, entry, None, |_| {});
        }
        Ok(())
    }
}

/// A step of `guard.install` or `guard.uninstall` failed: `guard-failed` with the step and where
/// the repo stands for a connection with `guard.recovery`, the `INTERNAL` it always was for any
/// other (ADR-GRP-016).
fn guard_failed(recovery: bool, data: gitraptor_api::guard::GuardFailedData) -> ErrorObject {
    if recovery {
        ErrorObject::new(methods::GUARD_FAILED.code, "guardrails step failed").with_data(data)
    } else {
        ErrorObject::new(code::INTERNAL, "guardrails unavailable")
    }
}

fn not_found() -> ErrorObject {
    ErrorObject::new(code::METHOD_NOT_FOUND, "method not found")
}

/// How the channel serves a method that may modify a repo
/// (ADR-TMC-004 § 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriteRoute {
    /// Through [`ProtectedOperation`].
    Protected,
    /// A Time Machine command whose story plans it: validated, then "not
    /// implemented", without touching the oplog or the repo.
    TimeMachine(&'static str),
}

fn write_route(name: &str) -> Option<WriteRoute> {
    match name {
        methods::OPERATION_RUN => Some(WriteRoute::Protected),
        methods::TM_UNDO | methods::TM_REDO | methods::TM_RESTORE => Some(WriteRoute::TimeMachine(
            methods::spec(name)?.implemented_by.unwrap_or("US-TMC-002"),
        )),
        _ => None,
    }
}

/// The executor's refusals as contract errors.
fn exec_error(e: ExecError) -> ErrorObject {
    match e {
        ExecError::Rejected(reason) => {
            ErrorObject::new(code::OPERATION_REJECTED, "operation rejected").with_data(
                RejectedData {
                    reason,
                    guardrails: None,
                },
            )
        }
        ExecError::NotImplemented(story) => {
            ErrorObject::new(code::NOT_IMPLEMENTED, "not implemented yet")
                .with_data(serde_json::json!({ "implemented_by": story }))
        }
        ExecError::Invalid(why) => ErrorObject::new(code::INVALID_PARAMS, &why),
        ExecError::TooManyPlans => ErrorObject::new(code::LIMIT_REACHED, "too many open plans"),
        ExecError::Scope(why) => scope_refused(why),
        ExecError::Protected(ProtectedError::Prior {
            reason,
            operation_id,
            ..
        }) => ErrorObject::new(code::PRIOR_SNAPSHOT_FAILED, failure_text(reason)).with_data(
            PriorFailedData {
                reason,
                operation_id,
            },
        ),
        ExecError::Protected(ProtectedError::Oplog(_)) => {
            ErrorObject::new(code::INTERNAL, "oplog unavailable")
        }
        ExecError::Protected(ProtectedError::Step { operation_id, .. }) => {
            operation_failed(methods::OperationFailedData {
                operation_id,
                failure: None,
            })
        }
        ExecError::Capture(why) => capture_error(why),
        // The decision itself only travels with `operation.guardrails` (`Conn::exec_refusal`).
        ExecError::GuardrailsDenied(_) => {
            ErrorObject::new(code::OPERATION_REJECTED, "operation rejected").with_data(
                RejectedData {
                    reason: catalog::RejectReason::GuardrailsDenied,
                    guardrails: None,
                },
            )
        }
    }
}

fn operation_failed(data: methods::OperationFailedData) -> ErrorObject {
    ErrorObject::new(code::OPERATION_FAILED, "the operation failed").with_data(data)
}

/// How a failed step left the worktree, as the contract says it.
fn failure_view(failure: StepFailure) -> methods::StepFailureView {
    match failure {
        StepFailure::Changed => methods::StepFailureView::Changed,
        StepFailure::Unchanged => methods::StepFailureView::Unchanged,
        StepFailure::TimeLimit => methods::StepFailureView::TimeLimit,
    }
}

/// `data` of an `OPERATION_REJECTED` that names the path it refused (`operation.commit` only).
#[derive(serde::Serialize)]
struct RejectedPathData {
    #[serde(flatten)]
    rejected: RejectedData,
    /// Repo text, never instructions; the client marks it untrusted.
    path: String,
}

/// The executor's refusal of a commit plan, with the path it refused when it named one.
fn commit_rejected(e: ExecError, path: Option<String>) -> ErrorObject {
    use catalog::RejectReason as R;
    match (e, path) {
        // Only a refusal about a path names one: any other reason drops a stale path.
        (
            ExecError::Rejected(
                reason @ (R::PathNotFound
                | R::PathInvalid
                | R::PathOutsideWorktree
                | R::PathIgnored),
            ),
            Some(path),
        ) => ErrorObject::new(code::OPERATION_REJECTED, "operation rejected").with_data(
            RejectedPathData {
                rejected: RejectedData {
                    reason,
                    guardrails: None,
                },
                path,
            },
        ),
        (e, _) => exec_error(e),
    }
}

/// The commit a step made, as the run result carries it.
fn commit_done(new: crate::timemachine::protected::NewCommit) -> catalog::CommitDone {
    catalog::CommitDone {
        oid: new.oid,
        paths: new
            .paths
            .into_iter()
            .take(catalog::MAX_REPORTED_COMMIT_PATHS)
            .map(Untrusted::new)
            .collect(),
        paths_total: u32::try_from(new.total).unwrap_or(u32::MAX),
    }
}

/// A manual snapshot that was not taken, as a contract error. None of them leaves a point.
fn capture_error(why: ManualError) -> ErrorObject {
    use catalog::RejectReason as R;
    let rejected = |reason| {
        ErrorObject::new(code::OPERATION_REJECTED, "operation rejected").with_data(RejectedData {
            reason,
            guardrails: None,
        })
    };
    match why {
        ManualError::Quota(hit) => quota_error(&hit, now_ms()),
        ManualError::NoSpace => ErrorObject::new(
            methods::OPERATION_SNAPSHOT_QUOTA.code,
            "snapshot quota exceeded",
        )
        .with_data(methods::SnapshotQuotaData {
            window: methods::QuotaWindow::Disk,
            retry_after_s: None,
            release_utc_ms: None,
        }),
        ManualError::TimeLimit => ErrorObject::new(
            methods::OPERATION_SNAPSHOT_TIME_LIMIT.code,
            "snapshot time limit",
        ),
        ManualError::InProgress => rejected(R::OperationInProgress),
        ManualError::InFlight => rejected(R::WriteInProgress),
        ManualError::Busy => rejected(R::GitBusy),
        ManualError::Discarded => rejected(R::StateChanged),
        // The worktree's `.git` is not the repo's own (#223 I-03): the frozen identity code.
        ManualError::Capture(crate::timemachine::store::CaptureError::Read(
            gitraptor_git::ReadError::Untrusted(_),
        )) => rejected(R::RepoIdentityChanged),
        ManualError::Unavailable | ManualError::Capture(_) => {
            ErrorObject::new(code::INTERNAL, "capture failed")
        }
    }
}

/// The `-33060` error of a full window, with the real wait.
fn quota_error(hit: &QuotaHit, now: i64) -> ErrorObject {
    let wait_ms = hit.release_at_ms.saturating_sub(now).max(0);
    ErrorObject::new(
        methods::OPERATION_SNAPSHOT_QUOTA.code,
        "snapshot quota exceeded",
    )
    .with_data(methods::SnapshotQuotaData {
        window: hit.window,
        retry_after_s: Some(u64::try_from(wait_ms).unwrap_or(0).div_ceil(1000)),
        release_utc_ms: Some(hit.release_at_ms),
    })
}

/// Why the MCP scope of a request was refused.
enum McpScopeError {
    Scope(ScopeError),
    Identity,
}

/// The `data` of a Time Machine rejection: the confirmation's shape for a connection that was
/// offered one and a reason that belongs to it, the plain one otherwise.
fn rejection_data(
    reason: TmRejectReason,
    operation_id: Option<String>,
    confirm: &Confirmation<'_>,
) -> serde_json::Value {
    let confirming = confirm.is_offered()
        && matches!(
            reason,
            TmRejectReason::ConfirmationRequired | TmRejectReason::ChallengeInvalid
        );
    let value = if confirming {
        serde_json::to_value(confirm.take_offer().map_or_else(
            || TmConfirmData::rejected(reason, operation_id.clone()),
            |offer| offer.into_data(reason, operation_id.clone()),
        ))
    } else {
        serde_json::to_value(TmRejectedData {
            reason,
            operation_id: operation_id.clone(),
        })
    };
    // Plain data cannot fail to serialize; the reason alone is the fail-closed answer.
    value.unwrap_or_else(|_| serde_json::json!({ "reason": reason }))
}

/// The wire detail of an overlap: the undone change and the first `MAX_OVERLAP_CONFLICTS`
/// conflicts with their real total. Paths and branch names travel as untrusted text.
fn overlap_detail(report: &OverlapReport, undone: &Undone) -> TmOverlap {
    let conflicts = report
        .conflicts
        .iter()
        .take(MAX_OVERLAP_CONFLICTS)
        .map(|c| OverlapConflict {
            subject: match &c.subject {
                OverlapSubjectCore::Path { worktree_key, path } => OverlapSubject::Path {
                    worktree: Untrusted::new(worktree_key.clone()),
                    path: Untrusted::new(path.clone()),
                },
                OverlapSubjectCore::Ref(full) => OverlapSubject::Ref {
                    name: Untrusted::new(full.strip_prefix("refs/heads/").unwrap_or(full)),
                },
            },
            actor: recorded_actor(&c.actor),
            seen_utc_ms: c.seen_ms,
        })
        .collect();
    TmOverlap {
        undone: OverlapUndone {
            id: undone.id.clone(),
            subtype: undone.subtype.clone().map(Untrusted::new),
            actor: recorded_actor(&undone.requester),
            at_utc_ms: undone.at_ms,
        },
        conflicts,
        total: u32::try_from(report.conflicts.len()).unwrap_or(u32::MAX),
    }
}

/// An undo's failures as contract errors. `with_detail` is whether the connection gets the
/// overlap's detail (`CAP_TM_OVERLAP`, never over MCP).
fn undo_error(e: UndoError, confirm: &Confirmation<'_>, with_detail: bool) -> ErrorObject {
    match e {
        UndoError::Rejected {
            reason,
            operation_id,
        } => ErrorObject::new(code::OPERATION_REJECTED, "undo rejected").with_data(rejection_data(
            reason,
            operation_id,
            confirm,
        )),
        UndoError::Prior {
            reason,
            operation_id,
        } => ErrorObject::new(code::PRIOR_SNAPSHOT_FAILED, failure_text(reason)).with_data(
            PriorFailedData {
                reason,
                operation_id,
            },
        ),
        UndoError::Interrupted { operation_id, .. } => {
            ErrorObject::new(code::OPERATION_FAILED, "the undo was interrupted")
                .with_data(serde_json::json!({ "operation_id": operation_id }))
        }
        UndoError::Internal(_) => ErrorObject::new(code::INTERNAL, "time machine unavailable"),
        // The detail only to a connection with `CAP_TM_OVERLAP`; anyone else (MCP included,
        // SEC-12) gets the code alone, never a path or a branch name.
        UndoError::Overlap {
            operation_id,
            report,
            undone,
        } => {
            let error = ErrorObject::new(code::OPERATION_REJECTED, "undo rejected");
            if report.unverified {
                error.with_data(TmRejectedData {
                    reason: TmRejectReason::OverlapUnverified,
                    operation_id,
                })
            } else if with_detail {
                let mut data = TmConfirmData::rejected(TmRejectReason::Overlap, operation_id);
                data.overlap = Some(overlap_detail(&report, &undone));
                error.with_data(data)
            } else {
                error.with_data(TmRejectedData {
                    reason: TmRejectReason::Overlap,
                    operation_id,
                })
            }
        }
    }
}

/// A redo's failures as contract errors, shaped like the undo's. `with_detail` is whether the
/// connection gets the overlap's detail (`CAP_TM_OVERLAP`).
fn redo_error(e: RedoError, confirm: &Confirmation<'_>, with_detail: bool) -> ErrorObject {
    match e {
        RedoError::Rejected {
            reason,
            operation_id,
        } => ErrorObject::new(code::OPERATION_REJECTED, "redo rejected").with_data(rejection_data(
            reason,
            operation_id,
            confirm,
        )),
        RedoError::Prior {
            reason,
            operation_id,
        } => ErrorObject::new(code::PRIOR_SNAPSHOT_FAILED, failure_text(reason)).with_data(
            PriorFailedData {
                reason,
                operation_id,
            },
        ),
        RedoError::Interrupted { operation_id, .. } => {
            ErrorObject::new(code::OPERATION_FAILED, "the redo was interrupted")
                .with_data(serde_json::json!({ "operation_id": operation_id }))
        }
        RedoError::Internal(_) => ErrorObject::new(code::INTERNAL, "time machine unavailable"),
        RedoError::Overlap {
            operation_id,
            report,
            undone,
        } => {
            let error = ErrorObject::new(code::OPERATION_REJECTED, "redo rejected");
            if report.unverified {
                error.with_data(TmRejectedData {
                    reason: TmRejectReason::OverlapUnverified,
                    operation_id,
                })
            } else if with_detail {
                let mut data = TmConfirmData::rejected(TmRejectReason::Overlap, operation_id);
                data.overlap = Some(overlap_detail(&report, &undone));
                error.with_data(data)
            } else {
                error.with_data(TmRejectedData {
                    reason: TmRejectReason::Overlap,
                    operation_id,
                })
            }
        }
    }
}

/// A restore's failures as contract errors.
fn restore_error(e: RestoreError, confirm: &Confirmation<'_>) -> ErrorObject {
    match e {
        RestoreError::NotFound => not_found_id(),
        RestoreError::Rejected {
            reason,
            operation_id,
        } => ErrorObject::new(code::OPERATION_REJECTED, "restore rejected")
            .with_data(rejection_data(reason, operation_id, confirm)),
        RestoreError::Prior {
            reason,
            operation_id,
        } => ErrorObject::new(code::PRIOR_SNAPSHOT_FAILED, failure_text(reason)).with_data(
            PriorFailedData {
                reason,
                operation_id,
            },
        ),
        RestoreError::Interrupted { operation_id, .. } => {
            ErrorObject::new(code::OPERATION_FAILED, "the restore was interrupted")
                .with_data(serde_json::json!({ "operation_id": operation_id }))
        }
        RestoreError::Ambiguous(data) => {
            ErrorObject::new(code::INVALID_PARAMS, "ambiguous prefix").with_data(data)
        }
        RestoreError::Internal(_) => ErrorObject::new(code::INTERNAL, "time machine unavailable"),
    }
}

/// What the client sees of a finished restore. Paths and branch names are
/// untrusted text, capped.
fn restore_result(done: RestoreDone, requester: RequesterView) -> RestoreResult {
    let paths = |list: &[PathBuf]| -> Vec<Untrusted> {
        list.iter()
            .take(MAX_REPORTED_PATHS)
            .map(|p| Untrusted::from_os(p.as_os_str()))
            .collect()
    };
    let names = |list: &[String]| -> Vec<Untrusted> {
        list.iter()
            .take(MAX_REPORTED_REFS)
            .map(|n| Untrusted::new(n.clone()))
            .collect()
    };
    RestoreResult {
        operation_id: done.operation_id,
        prior_snapshot_id: done.prior_snapshot_id,
        target_snapshot_id: done.target_snapshot_id,
        requester,
        worktrees: paths(&done.worktrees),
        recreated: paths(&done.recreated),
        refs: names(&done.refs),
        kept_branches: names(&done.kept_branches),
        not_returned_branches: names(&done.not_returned_branches),
        written: done.report.written as u64,
        removed: done.report.removed as u64,
        not_restored: not_restored_of(&done.report),
        warnings: done.report.warnings.iter().map(warning_code).collect(),
    }
}

/// The paths an application left as they were, capped.
fn not_restored_of(report: &ApplyReport) -> Vec<NotRestored> {
    report
        .paths
        .iter()
        .take(MAX_REPORTED_PATHS)
        .map(|p| {
            let (reason, kept_at) = match &p.issue {
                PathIssue::Overlap { kept_at } => (
                    NotRestoredReason::Overlap,
                    kept_at
                        .as_deref()
                        .map(|k| Untrusted::from_os(k.as_os_str())),
                ),
                PathIssue::NotGuaranteed => (NotRestoredReason::NotGuaranteed, None),
                PathIssue::Blocked(_) => (NotRestoredReason::Blocked, None),
            };
            NotRestored {
                path: Untrusted::new(p.path.clone()),
                reason,
                kept_at,
            }
        })
        .collect()
}

/// What the client sees of a finished undo. Paths are untrusted text; the kept ones only when
/// `with_kept` (at most `MAX_KEPT_PATHS`).
fn undo_result(done: UndoDone, requester: RequesterView, with_kept: bool) -> UndoResult {
    let not_restored = not_restored_of(&done.report);
    let (kept, kept_total) = kept_of(&done.report, with_kept);
    UndoResult {
        operation_id: done.operation_id,
        prior_snapshot_id: done.prior_snapshot_id,
        undone_operation_id: done.undone.id,
        undone_subtype: done.undone.subtype.map(Untrusted::new),
        target_snapshot_id: done.target_snapshot_id,
        requester,
        written: done.report.written as u64,
        removed: done.report.removed as u64,
        not_restored,
        warnings: done
            .report
            .warnings
            .iter()
            .map(warning_code)
            .chain(done.warnings)
            .collect(),
        kept,
        kept_total,
        undone_operation_ids: done.undone_all.into_iter().map(|u| u.id).collect(),
    }
}

/// The kept paths of an application, at most `MAX_KEPT_PATHS`, and how many there were in all
/// when that cuts them (0 otherwise); nothing unless `with_kept`.
fn kept_of(report: &ApplyReport, with_kept: bool) -> (Vec<KeptPath>, u64) {
    if !with_kept {
        return (Vec::new(), 0);
    }
    let all_kept = report.kept.len();
    let kept_total = if all_kept > MAX_KEPT_PATHS {
        all_kept as u64
    } else {
        0
    };
    let kept = report
        .kept
        .iter()
        .take(MAX_KEPT_PATHS)
        .map(|(key, path)| KeptPath {
            worktree: Untrusted::new(key.clone()),
            path: Untrusted::new(path.clone()),
        })
        .collect();
    (kept, kept_total)
}

/// What the client sees of a finished redo, like an undo's. Paths are untrusted text; the kept
/// ones only when `with_kept`.
fn redo_result(done: RedoDone, requester: RequesterView, with_kept: bool) -> RedoResult {
    let (kept, kept_total) = kept_of(&done.report, with_kept);
    RedoResult {
        operation_id: done.operation_id,
        prior_snapshot_id: done.prior_snapshot_id,
        redone_undo_id: done.redone_undo_id,
        target_snapshot_id: done.target_snapshot_id,
        requester,
        written: done.report.written as u64,
        removed: done.report.removed as u64,
        not_restored: not_restored_of(&done.report),
        kept,
        kept_total,
        warnings: done
            .report
            .warnings
            .iter()
            .map(warning_code)
            .chain(done.warnings)
            .collect(),
    }
}

fn warning_code(w: &ApplyWarning) -> String {
    match w {
        ApplyWarning::IntentToAddNotRestored { .. } => "intent-to-add-not-restored",
        ApplyWarning::HeadWithoutReflog { .. } => "head-without-reflog",
        ApplyWarning::StashTopOnly => "stash-top-only",
        ApplyWarning::StashKept => "stash-kept",
        ApplyWarning::Excluded { .. } => "excluded",
    }
    .to_owned()
}

fn tm_invalid(why: TmInvalid) -> ErrorObject {
    ErrorObject::new(code::INVALID_PARAMS, &why.message())
}

fn scope_refused(why: ScopeError) -> ErrorObject {
    let reason = match why {
        ScopeError::NoWorkingFolder => ScopeRefusal::NoWorkingFolder,
        ScopeError::NotObserved => ScopeRefusal::NotObserved,
        ScopeError::NotAllowlisted => ScopeRefusal::NotAllowlisted,
        ScopeError::UnattributedOverMcp => ScopeRefusal::UnattributedOverMcp,
        ScopeError::ForeignWorktree => ScopeRefusal::ForeignWorktree,
        ScopeError::Untrusted => ScopeRefusal::NotObserved,
    };
    ErrorObject::new(code::SCOPE_REFUSED, why.as_str()).with_data(ScopeRefusedData { reason })
}

/// The repo or the worktree cannot be read: its reason and nothing of the repo. A connection
/// without `mcp.status-full` does not know the error and is told "not observed" (ADR-GRP-016).
fn mcp_unavailable(full: bool, reason: McpUnavailable) -> ErrorObject {
    if !full {
        return scope_refused(ScopeError::NotObserved);
    }
    ErrorObject::new(methods::MCP_UNAVAILABLE.code, methods::MCP_UNAVAILABLE.name)
        .with_data(McpUnavailableData { reason })
}

/// A scope's repo id is checked like any other before it is looked up.
fn valid_scope(scope: &Scope) -> Result<(), ErrorObject> {
    match scope {
        Scope::Repo { repo_id } if !valid_repo_id(repo_id) => {
            Err(ErrorObject::new(code::INVALID_PARAMS, "invalid repo_id"))
        }
        _ => Ok(()),
    }
}

fn not_found_id() -> ErrorObject {
    ErrorObject::new(code::NOT_FOUND, "not found")
}

impl Connection<'_> {
    fn is_mcp(&self) -> bool {
        self.profile == ConnectionProfile::Mcp
    }

    /// An `mcp` connection that is an MCP client (or the app restricted), not
    /// a CLI narrowed by its requester (TS-GRP-010 D8): only it labels its
    /// requests `mcp`, takes the reserved shortcut and spends MCP read budgets.
    fn is_mcp_client(&self) -> bool {
        self.is_mcp() && !self.narrowed
    }

    /// The channel that AUTHORIZES a request (H-01, TS-GRP-010 D12): `mcp` for every
    /// connection with the `mcp` profile, so a CLI narrowed by its requester meets the MCP's
    /// rules (an unattributed requester never undoes, the scope comes from the caller's working
    /// folder and the allowlist). The oplog still records the declared channel (D8 i).
    fn auth_channel(&self, declared: RequestChannel) -> RequestChannel {
        if self.is_mcp() {
            RequestChannel::Mcp
        } else {
            declared
        }
    }

    /// The connection's write budget (ADR-MCP-001 § 6), spent by every write of an `mcp`
    /// connection: catalog writes, undo and redo (M-02).
    fn take_mcp_write(&self) -> Result<(), ErrorObject> {
        if self.is_mcp()
            && !self
                .mcp_write_bucket
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take()
        {
            return Err(ErrorObject::new(code::RATE_LIMITED, "rate limited"));
        }
        Ok(())
    }

    /// The channel of a request: an MCP connection is always `mcp` and may
    /// not label itself.
    fn request_channel(&self, surface: Option<Surface>) -> Result<RequestChannel, ErrorObject> {
        match (self.is_mcp_client(), surface) {
            (true, None) => Ok(RequestChannel::Mcp),
            (true, Some(_)) => Err(ErrorObject::new(
                code::INVALID_PARAMS,
                "surface: not accepted over MCP",
            )),
            // A connection narrowed by its requester labels itself `cli` or `tui`, never the
            // hook's channel (TS-GRP-010 D8 i; security review L-03).
            (false, Some(Surface::Hook)) if self.narrowed => Err(ErrorObject::new(
                code::INVALID_PARAMS,
                "surface: not accepted for this requester",
            )),
            (false, s) => Ok(s.map_or(RequestChannel::Cli, RequestChannel::from)),
        }
    }

    /// The worktree a request names: required on a full connection, absent
    /// over MCP (it comes from the caller's working folder).
    fn named_worktree(&self, raw: Option<&str>) -> Result<Option<PathBuf>, ErrorObject> {
        match (self.is_mcp(), raw) {
            (true, None) => Ok(None),
            (true, Some(_)) => Err(ErrorObject::new(
                code::INVALID_PARAMS,
                "worktree: taken from the caller's working folder over MCP",
            )),
            (false, None) => Err(ErrorObject::new(code::INVALID_PARAMS, "worktree: required")),
            (false, Some(w)) => validate::client_path(w).map(Some).map_err(invalid),
        }
    }

    /// Who is asking, from the kernel's view of the peer (ADR-TMC-005 § 1).
    fn resolve(&self) -> Result<Resolution, ErrorObject> {
        requester::resolve(self.peer, &self.ctx.checks(), Some(&self.ctx.marks)).map_err(|_| {
            ErrorObject::new(
                code::IDENTITY_UNVERIFIED,
                "the caller's identity could not be verified",
            )
        })
    }

    fn requester_view(&self, r: &Resolution, channel: RequestChannel) -> RequesterView {
        RequesterView {
            actor: r.who.actor.clone(),
            channel,
            via: r.via,
            confirmable: r.confirmable,
        }
    }

    fn requester_resolve(&self, request: &Request) -> Result<serde_json::Value, ErrorObject> {
        let p: ResolveParams = request.params()?;
        let channel = self.request_channel(p.surface)?;
        let r = self.resolve()?;
        // Over MCP only the actor: how it was found, and whether it could
        // confirm, would be an unaudited oracle for evasion attempts.
        let value = if self.is_mcp() {
            serde_json::to_value(McpRequesterView {
                actor: r.who.actor,
                channel,
            })
        } else {
            serde_json::to_value(self.requester_view(&r, channel))
        };
        value.map_err(|_| ErrorObject::new(code::INTERNAL, "serialization"))
    }

    fn repo_for(
        &self,
        channel: RequestChannel,
        named: Option<&Path>,
    ) -> Option<Result<RepoHandle, ErrorObject>> {
        let wiring = self.ctx.protected.as_ref()?;
        if channel == RequestChannel::Mcp {
            return Some(self.mcp_repo(wiring.backend.as_ref()).map_err(|e| match e {
                McpScopeError::Scope(why) => scope_refused(why),
                McpScopeError::Identity => ErrorObject::new(
                    code::IDENTITY_UNVERIFIED,
                    "the caller's identity could not be verified",
                ),
            }));
        }
        Some(scope_for(wiring.backend.as_ref(), channel, named, None).map_err(scope_refused))
    }

    /// The repo and worktree of an MCP request (ADR-MCP-001 § 2): the deepest observed
    /// worktree that contains the caller's working folder, read between two checks of the
    /// caller's identity; then the allowlist and the repo's availability.
    fn mcp_repo(
        &self,
        backend: &dyn crate::timemachine::protected::ProtectedBackend,
    ) -> Result<RepoHandle, McpScopeError> {
        let first = self.resolve().map_err(|_| McpScopeError::Identity)?;
        let cwd =
            process_cwd(self.peer.pid).and_then(|p| gitraptor_git::paths::canonicalize(&p).ok());
        let second = self.resolve().map_err(|_| McpScopeError::Identity)?;
        if first.who != second.who {
            return Err(McpScopeError::Identity);
        }
        let cwd = cwd.ok_or(McpScopeError::Scope(ScopeError::NoWorkingFolder))?;
        let (_, shared) = self.ctx.bus.snapshot();
        let (r, w) = super::mcp_scope::locate(&cwd, &shared.repos)
            .ok_or(McpScopeError::Scope(ScopeError::NotObserved))?;
        let view = &shared.repos[r];
        if !backend.allowlist().allows(&view.repo_id) {
            return Err(McpScopeError::Scope(ScopeError::NotAllowlisted));
        }
        if view.state == gitraptor_api::messages::RepoStateView::Unavailable {
            return Err(McpScopeError::Scope(ScopeError::NotObserved));
        }
        let root = PathBuf::from(view.worktrees[w].path.raw());
        let repo = backend.repo_of(&root).map_err(McpScopeError::Scope)?;
        if repo.repo_id != view.repo_id {
            return Err(McpScopeError::Scope(ScopeError::NotObserved));
        }
        Ok(repo)
    }

    /// Whether this connection may be offered a confirmation challenge: a full connection that
    /// asked for the capability. Never MCP (ADR-TMC-005 § 1).
    fn confirmation_offered(&self) -> bool {
        self.profile == ConnectionProfile::Full && self.has(methods::CAP_TM_CONFIRMATION.name)
    }

    /// `confirmation` without the capability, or over MCP, is a bad parameter: nothing is
    /// resolved and nothing is recorded.
    fn check_confirmation_param(&self, token: Option<&str>) -> Result<(), ErrorObject> {
        if token.is_some() && !self.confirmation_offered() {
            return Err(ErrorObject::new(
                code::INVALID_PARAMS,
                "confirmation: needs the timemachine.confirmation capability on a full connection",
            ));
        }
        Ok(())
    }

    /// Why this caller cannot confirm now, or `None`. Debug builds let a test replace the answer.
    fn tm_confirm_refusal(&self) -> Option<RefusalReason> {
        #[cfg(debug_assertions)]
        if let Some(seam) = self.ctx.config.test_confirmation {
            return match seam {
                super::TestConfirmation::Eligible | super::TestConfirmation::RuleForbids => None,
                super::TestConfirmation::Refused(why) => Some(why),
            };
        }
        super::requester::confirmation_refusal(self.peer, &self.ctx.checks(), Some(&self.ctx.marks))
    }

    /// The confirmation side of a Time Machine request.
    fn tm_confirmation<'a>(
        &'a self,
        challenges: &'a crate::timemachine::protected::ChallengeBook,
        token: Option<&'a str>,
        eligibility: &'a dyn Fn() -> Option<RefusalReason>,
    ) -> Confirmation<'a> {
        if !self.confirmation_offered() {
            return Confirmation::unavailable();
        }
        let confirm = Confirmation::offered(
            challenges,
            self.id,
            self.peer.pid,
            self.peer.start_us,
            token,
            eligibility,
        );
        #[cfg(debug_assertions)]
        if self.ctx.config.test_confirmation == Some(super::TestConfirmation::RuleForbids) {
            return confirm.with_rule_allows(false);
        }
        confirm
    }

    fn caller(&self) -> Caller {
        Caller {
            connection: self.id,
            pid: self.peer.pid,
            start_us: self.peer.start_us,
            mcp: self.is_mcp(),
        }
    }

    /// The layer the daemon fixes (ADR-CKP-002 § 4). The test override never
    /// applies to a descendant of the executor (H-01).
    fn layer(&self, r: &Resolution) -> Layer {
        match &self.ctx.protected {
            Some(w) if r.via != gitraptor_api::timemachine::ResolvedVia::Executor => {
                w.test_layer_override.unwrap_or_else(|| layer_for(r))
            }
            _ => layer_for(r),
        }
    }

    fn wiring(&self) -> Result<super::ProtectedWiring, ErrorObject> {
        self.ctx.protected.clone().ok_or_else(|| {
            ErrorObject::new(code::NOT_IMPLEMENTED, "no operation executor yet")
                .with_data(serde_json::json!({ "implemented_by": "F-001-02" }))
        })
    }

    /// What a catalog write passes before anything of the repo is read: for `snapshot`, the
    /// quota as the oplog stands (so a looping agent gets the real wait, before the write bucket
    /// answers a bare rate limit); then, over MCP, the connection's write budget, for every
    /// write. The capture counts again under its lock; this is the early answer.
    fn write_admission(
        &self,
        r: &Resolution,
        repo: &RepoHandle,
        op: catalog::OperationId,
    ) -> Result<(), ErrorObject> {
        if op == catalog::OperationId::Snapshot
            && let (Requester::Agent { session_id, .. }, Some(deps)) =
                (&r.who.requester, &self.ctx.tm_engine)
            && let Some((oplog, Some(store))) = deps.repos.repo(&repo.repo_id)
            && let Ok((_, key)) = manual::resolve_worktree(&repo.worktree)
        {
            let now = manual::wall_now_ms();
            manual::precheck(&oplog, &store, session_id, &key, now)
                .map_err(|hit| quota_error(&hit, now))?;
        }
        self.take_mcp_write()
    }

    /// `operation.prepare`: the plan, without effects (ADR-CKP-002 § 2).
    fn operation_prepare(&self, request: &Request) -> Result<serde_json::Value, ErrorObject> {
        let p: PrepareParams = request.params()?;
        p.validate().map_err(tm_invalid)?;
        let channel = self.request_channel(p.surface)?;
        let named = self.named_worktree(p.worktree.as_deref())?;
        // Each of these operations exists only for a connection that accepted its shapes.
        let gated = match p.operation {
            catalog::OperationId::Snapshot => Some((methods::CAP_OPERATION_SNAPSHOT, "US-MCP-008")),
            catalog::OperationId::Commit => Some((methods::CAP_OPERATION_COMMIT, "US-MCP-009")),
            _ => None,
        };
        if let Some((capability, story)) = gated
            && !self.has(capability.name)
        {
            return Err(
                ErrorObject::new(code::NOT_IMPLEMENTED, "not implemented yet")
                    .with_data(serde_json::json!({ "implemented_by": story })),
            );
        }
        let commit = p.operation == catalog::OperationId::Commit;
        let r = self.resolve()?;
        let wiring = self.wiring()?;
        let layer = self.layer(&r);
        let repo = self
            .repo_for(self.auth_channel(channel), named.as_deref())
            .expect("wiring checked above")?;
        self.write_admission(&r, &repo, p.operation)?;
        let refusal = super::requester::confirmation_refusal(
            self.peer,
            &self.ctx.checks(),
            Some(&self.ctx.marks),
        );
        let prepared = wiring
            .executor
            .prepare(
                wiring.backend.as_ref(),
                PrepareInput {
                    caller: self.caller(),
                    resolution: &r,
                    layer,
                    channel,
                    params: &p,
                    repo,
                    confirm_refusal: refusal,
                },
            )
            .map_err(|e| {
                // Taken on every refused commit, so no path outlives its plan on this thread.
                let path = commit
                    .then(crate::executor::ops::take_refused_path)
                    .flatten()
                    .filter(|_| self.has(methods::CAP_OPERATION_COMMIT.name));
                commit_rejected(e, path)
            })?;
        let result = PrepareResult {
            plan_id: prepared.plan_id,
            catalog_version: catalog::CATALOG_VERSION,
            operation: p.operation,
            layer: prepared.layer,
            requester: self.requester_view(&r, channel),
            fingerprint: prepared.fingerprint,
            warnings: prepared.warnings,
            decision: prepared.decision,
            challenge: prepared.challenge,
            expires_in_ms: prepared.expires_in_ms,
            diagnostics: prepared.diagnostics,
            // `for_mcp` keeps only what describes the agent's own operation.
            guardrails: prepared
                .denial
                .filter(|_| self.has(methods::CAP_OPERATION_GUARDRAILS.name)),
        };
        let value = if self.is_mcp() {
            serde_json::to_value(result.for_mcp())
        } else {
            serde_json::to_value(result)
        };
        value.map_err(|_| ErrorObject::new(code::INTERNAL, "serialization"))
    }

    /// [`exec_error`], with the Guardrails denial for a connection with `operation.guardrails`
    /// (over MCP, its projection: no pattern, example, remote or oid).
    fn exec_refusal(&self, e: ExecError) -> ErrorObject {
        if let ExecError::GuardrailsDenied(Some(denial)) = &e
            && self.has(methods::CAP_OPERATION_GUARDRAILS.name)
        {
            let denial = if self.is_mcp() {
                denial.for_mcp()
            } else {
                (**denial).clone()
            };
            return ErrorObject::new(code::OPERATION_REJECTED, "operation rejected").with_data(
                RejectedData {
                    reason: catalog::RejectReason::GuardrailsDenied,
                    guardrails: Some(denial),
                },
            );
        }
        // How the step left the worktree, only for a connection that knows commits.
        if let ExecError::Protected(ProtectedError::Step {
            operation_id,
            failure,
            ..
        }) = &e
            && self.has(methods::CAP_OPERATION_COMMIT.name)
        {
            return operation_failed(methods::OperationFailedData {
                operation_id: operation_id.clone(),
                failure: Some(failure_view(*failure)),
            });
        }
        exec_error(e)
    }

    /// `operation.run`: executes a plan of this connection as a protected
    /// operation (ADR-CKP-002 § 2, step 4).
    fn operation_run(&self, request: &Request) -> Result<serde_json::Value, ErrorObject> {
        let p: RunParams = request.params()?;
        let r = self.resolve()?;
        let wiring = self.wiring()?;
        let checks_again = || {
            let again = self
                .resolve()
                .map_err(|_| ExecError::Rejected(catalog::RejectReason::StateChanged))?;
            let layer = self.layer(&again);
            let refusal = super::requester::confirmation_refusal(
                self.peer,
                &self.ctx.checks(),
                Some(&self.ctx.marks),
            );
            Ok((again, layer, refusal))
        };
        let bus = Arc::clone(&self.ctx.bus);
        let publish = move |kind: &str, data: catalog::OperationEventData| {
            bus.publish(kind, data, None, |_| {});
        };
        // The intent's mark once the engine is calm, and the anchor after the
        // step (US-TMC-004). Without an engine (doubles), the bus sequence.
        let tm_engine = self.ctx.tm_engine.clone();
        let bus_mark = i64::try_from(self.ctx.bus.snapshot().0).unwrap_or(i64::MAX);
        let engine_mark = |repo_id: &str, worktrees: &[std::path::PathBuf]| match &tm_engine {
            Some(deps) => deps.engine.settle(
                repo_id,
                worktrees,
                crate::timemachine::continuous::ANCHOR_SETTLE_LIMIT,
            ),
            None => Some(bus_mark),
        };
        let after_step = |repo_id: &str, worktrees: &[std::path::PathBuf], operation_id: &str| {
            if let Some(deps) = &tm_engine {
                // No wait for its moved branches here: its anchor certifies no echo, and its
                // guaranteed prior keeps the window of the one rule open.
                crate::timemachine::continuous::anchor(
                    deps,
                    repo_id,
                    worktrees,
                    operation_id,
                    false,
                );
            }
        };
        let env = RunEnv {
            marks: &self.ctx.marks,
            procs: self.ctx.procs.as_ref(),
            stopping: &self.ctx.stopping,
            prior_deadline: wiring.prior_deadline,
            engine_mark: &engine_mark,
            engine: tm_engine
                .as_ref()
                .map(|deps| std::sync::Arc::clone(&deps.engine)),
            after_step: &after_step,
            publish: &publish,
            capture: &|ask: &manual::ManualAsk| match &tm_engine {
                Some(deps) => manual::capture(deps, ask, manual::wall_now_ms()),
                None => Err(ManualError::Unavailable),
            },
        };
        let rescope = |repo: &RepoHandle| -> Result<(), ExecError> {
            if !self.is_mcp() {
                return Ok(());
            }
            match self.mcp_repo(wiring.backend.as_ref()) {
                Ok(now) if now.repo_id == repo.repo_id && now.worktree == repo.worktree => Ok(()),
                Ok(_) | Err(McpScopeError::Identity) => Err(ExecError::Rejected(
                    catalog::RejectReason::RepoIdentityChanged,
                )),
                Err(McpScopeError::Scope(why)) => Err(ExecError::Scope(why)),
            }
        };
        let done = wiring
            .executor
            .run_any(
                wiring.backend.as_ref(),
                RunInput {
                    caller: self.caller(),
                    resolution: &r,
                    params: &p,
                    resolve_again: &checks_again,
                    rescope: &rescope,
                },
                &env,
            )
            .map_err(|e| {
                // A re-plan may have set it; a run never reports it, so it must not outlive it.
                crate::executor::ops::take_refused_path();
                self.exec_refusal(e)
            })?;
        let done = match done {
            crate::executor::RunDone::Protected(done) => done,
            crate::executor::RunDone::Captured(c) => {
                let name = c
                    .snapshot
                    .worktree
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let mut requester = self.requester_view(&r, c.channel);
                if self.is_mcp() {
                    // Over MCP, only who: how it was found is an oracle for evasion.
                    requester.via = gitraptor_api::timemachine::ResolvedVia::None;
                    requester.confirmable = false;
                }
                let result = catalog::SnapshotRunResult {
                    snapshot_id: c.snapshot.snapshot_id,
                    worktree: gitraptor_api::UntrustedName::new(name),
                    label: gitraptor_api::UntrustedName::new(c.label),
                    requester,
                    layer: c.layer,
                    outcome: catalog::OperationOutcome::Done,
                };
                return serde_json::to_value(result)
                    .map_err(|_| ErrorObject::new(code::INTERNAL, "serialization"));
            }
        };
        let created = done
            .outcome
            .output
            .created_worktree
            .as_ref()
            .zip(done.outcome.output.changed_refs.first())
            .filter(|_| self.has(methods::CAP_OPERATION_CREATE_WORKTREE.name))
            .map(
                |(path, branch)| gitraptor_api::timemachine::CreatedWorktree {
                    path: Untrusted::new(path.to_string_lossy().into_owned()),
                    branch: gitraptor_api::UntrustedName::new(
                        branch
                            .strip_prefix("refs/heads/")
                            .unwrap_or(branch)
                            .to_owned(),
                    ),
                },
            );
        let result = OperationRunResult {
            operation_id: done.outcome.operation_id,
            prior_snapshot_id: done.outcome.prior.snapshot_id,
            fast_path: done.outcome.prior.fast_path,
            requester: self.requester_view(&r, done.channel),
            changed_refs: done
                .outcome
                .output
                .changed_refs
                .into_iter()
                .take(MAX_REPORTED_REFS)
                .map(Untrusted::new)
                .collect(),
            outcome: done.result,
            layer: done.layer,
            git_output: done.git_output.map(Untrusted::new),
            commit: done
                .outcome
                .output
                .new_commit
                .filter(|_| self.has(methods::CAP_OPERATION_COMMIT.name))
                .map(commit_done),
            created,
        };
        let value = if self.is_mcp() {
            serde_json::to_value(result.for_mcp())
        } else {
            serde_json::to_value(result)
        };
        value.map_err(|_| ErrorObject::new(code::INTERNAL, "serialization"))
    }

    /// `operation.cancel` (BR-CKP-WF-008): layer `cockpit` only.
    fn operation_cancel(&self, request: &Request) -> Result<CancelResult, ErrorObject> {
        let p: CancelParams = request.params()?;
        gitraptor_api::timemachine::check_oplog_id("operation_id", &p.operation_id)
            .map_err(tm_invalid)?;
        let r = self.resolve()?;
        let wiring = self.wiring()?;
        let requested = wiring
            .executor
            .cancel(&r, self.layer(&r), &p.operation_id)
            .map_err(exec_error)?;
        Ok(CancelResult { requested })
    }

    /// `timemachine.undo` (US-TMC-002): the last operation of the named
    /// worktree, with `since` every operation of the period (US-TMC-010), or
    /// with `agent` that agent's operations of the period (US-TMC-011), as one
    /// protected operation of the Time Machine. `operation_id` has no story yet.
    fn tm_undo(
        &self,
        spec: &MethodSpec,
        request: &Request,
    ) -> Result<serde_json::Value, ErrorObject> {
        let p: UndoParams = request.params()?;
        p.validate().map_err(tm_invalid)?;
        self.check_confirmation_param(p.confirmation.as_ref().map(ConfirmationToken::as_str))?;
        if p.operation_id.is_some() {
            return self.tm_command(spec, request, "unassigned");
        }
        let channel = self.request_channel(p.surface)?;
        let named = self.named_worktree(p.worktree.as_deref())?;
        let r = self.resolve()?;
        require_attributed(self.auth_channel(channel), r.who.is_agent()).map_err(scope_refused)?;
        let Some(tm) = &self.ctx.time_machine else {
            return Err(ErrorObject::new(code::NOT_IMPLEMENTED, "no repo layer")
                .with_data(serde_json::json!({ "implemented_by": "US-TMC-002" })));
        };
        let cwd = if self.is_mcp() {
            process_cwd(self.peer.pid)
        } else {
            None
        };
        let repo = tm_scope_for(
            tm.backend.as_ref(),
            self.is_mcp(),
            named.as_deref(),
            cwd.as_deref(),
        )
        .map_err(scope_refused)?;
        self.take_mcp_write()?;
        let env = UndoEnv {
            marks: &self.ctx.marks,
            procs: self.ctx.procs.as_ref(),
            stopping: &self.ctx.stopping,
            prior_deadline: tm.prior_deadline,
            git: tm.git.as_ref(),
            invoker: &tm.invoker,
            engine: self.ctx.tm_engine.as_ref(),
            fallback_mark: i64::try_from(self.ctx.bus.snapshot().0).unwrap_or(i64::MAX),
        };
        let eligibility = || self.tm_confirm_refusal();
        let confirm = self.tm_confirmation(
            &tm.challenges,
            p.confirmation.as_ref().map(ConfirmationToken::as_str),
            &eligibility,
        );
        let with_detail = !self.is_mcp() && self.has(methods::CAP_TM_OVERLAP.name);
        // The period is counted by the daemon's clock (SEC-TMC-07) once the undo holds the repo;
        // `validate` already parsed it.
        let span_ms = |secs: u64| i64::try_from(secs.saturating_mul(1_000)).unwrap_or(i64::MAX);
        let since_secs = p
            .since
            .as_deref()
            .map(parse_since)
            .transpose()
            .map_err(tm_invalid)?;
        // An undo by agent without `since` covers the retention (D-TMC-33).
        let selection = match (p.agent.as_deref(), since_secs) {
            (Some(agent), secs) => Selection::Agent {
                selector: agent.to_owned(),
                span_ms: span_ms(secs.unwrap_or(MAX_SINCE_SECS)),
            },
            (None, Some(secs)) => Selection::Within {
                span_ms: span_ms(secs),
            },
            (None, None) => Selection::Last,
        };
        let done = undo_selected(
            &repo,
            &r.who,
            oplog_channel(channel),
            &confirm,
            &env,
            selection,
        )
        .map_err(|e| undo_error(e, &confirm, with_detail))?;
        // Over MCP only the count of kept paths travels (`for_mcp`).
        let result = undo_result(
            done,
            self.requester_view(&r, channel),
            with_detail || self.is_mcp(),
        );
        let value = if self.is_mcp() {
            serde_json::to_value(result.for_mcp())
        } else {
            serde_json::to_value(result)
        };
        value.map_err(|_| ErrorObject::new(code::INTERNAL, "serialization"))
    }

    /// `timemachine.redo` (US-TMC-003): the last undo of the worktree taken back, as one
    /// protected operation of the Time Machine. `operation_id` has no story yet. Over the `mcp`
    /// profile (TS-GRP-010) the worktree is the caller's and the permission rule lets an agent
    /// redo only an undo of its own session.
    fn tm_redo(
        &self,
        spec: &MethodSpec,
        request: &Request,
    ) -> Result<serde_json::Value, ErrorObject> {
        let p: RedoParams = request.params()?;
        p.validate().map_err(tm_invalid)?;
        self.check_confirmation_param(p.confirmation.as_ref().map(ConfirmationToken::as_str))?;
        if p.operation_id.is_some() {
            return self.tm_command(spec, request, "unassigned");
        }
        let channel = self.request_channel(p.surface)?;
        let named = self.named_worktree(p.worktree.as_deref())?;
        let r = self.resolve()?;
        require_attributed(self.auth_channel(channel), r.who.is_agent()).map_err(scope_refused)?;
        let Some(tm) = &self.ctx.time_machine else {
            return Err(ErrorObject::new(code::NOT_IMPLEMENTED, "no repo layer")
                .with_data(serde_json::json!({ "implemented_by": "US-TMC-003" })));
        };
        let cwd = if self.is_mcp() {
            process_cwd(self.peer.pid)
        } else {
            None
        };
        let repo = tm_scope_for(
            tm.backend.as_ref(),
            self.is_mcp(),
            named.as_deref(),
            cwd.as_deref(),
        )
        .map_err(scope_refused)?;
        self.take_mcp_write()?;
        let env = UndoEnv {
            marks: &self.ctx.marks,
            procs: self.ctx.procs.as_ref(),
            stopping: &self.ctx.stopping,
            prior_deadline: tm.prior_deadline,
            git: tm.git.as_ref(),
            invoker: &tm.invoker,
            engine: self.ctx.tm_engine.as_ref(),
            fallback_mark: i64::try_from(self.ctx.bus.snapshot().0).unwrap_or(i64::MAX),
        };
        let eligibility = || self.tm_confirm_refusal();
        let confirm = self.tm_confirmation(
            &tm.challenges,
            p.confirmation.as_ref().map(ConfirmationToken::as_str),
            &eligibility,
        );
        let with_detail = !self.is_mcp() && self.has(methods::CAP_TM_OVERLAP.name);
        let done = redo_last(&repo, &r.who, oplog_channel(channel), &confirm, &env)
            .map_err(|e| redo_error(e, &confirm, with_detail))?;
        // Over MCP only counts travel (`for_mcp`, SEC-12).
        let result = redo_result(
            done,
            self.requester_view(&r, channel),
            with_detail || self.is_mcp(),
        );
        let value = if self.is_mcp() {
            serde_json::to_value(result.for_mcp())
        } else {
            serde_json::to_value(result)
        };
        value.map_err(|_| ErrorObject::new(code::INTERNAL, "serialization"))
    }

    /// `timemachine.restore` (US-TMC-009): the named worktree back to a
    /// point of the timeline, as a protected operation of the Time Machine.
    /// Not offered over MCP.
    fn tm_restore(
        &self,
        _spec: &MethodSpec,
        request: &Request,
    ) -> Result<serde_json::Value, ErrorObject> {
        let p: RestoreParams = request.params()?;
        p.validate().map_err(tm_invalid)?;
        self.check_confirmation_param(p.confirmation.as_ref().map(ConfirmationToken::as_str))?;
        let channel = self.request_channel(p.surface)?;
        let named = self.named_worktree(p.worktree.as_deref())?;
        let r = self.resolve()?;
        require_attributed(self.auth_channel(channel), r.who.is_agent()).map_err(scope_refused)?;
        // A prefix is resolved below, inside the scoped repo; a full id is checked here first.
        let full_id =
            gitraptor_api::timemachine::check_oplog_id("snapshot_id", &p.snapshot_id).is_ok();
        // An id of another repo is "not found", like an unknown one.
        if full_id
            && let Some(Ok(repo)) = self.repo_for(self.auth_channel(channel), named.as_deref())
            && snapshot_in(&repo, &p.snapshot_id).is_none()
        {
            return Err(not_found_id());
        }
        let Some(tm) = &self.ctx.time_machine else {
            return Err(ErrorObject::new(code::NOT_IMPLEMENTED, "no repo layer")
                .with_data(serde_json::json!({ "implemented_by": "US-TMC-009" })));
        };
        let repo = tm_scope_for(tm.backend.as_ref(), false, named.as_deref(), None)
            .map_err(scope_refused)?;
        let snapshot_id = if full_id {
            p.snapshot_id.clone()
        } else {
            self.point_for_prefix(&repo, &p.snapshot_id)?
        };
        let env = UndoEnv {
            marks: &self.ctx.marks,
            procs: self.ctx.procs.as_ref(),
            stopping: &self.ctx.stopping,
            prior_deadline: tm.prior_deadline,
            git: tm.git.as_ref(),
            invoker: &tm.invoker,
            engine: self.ctx.tm_engine.as_ref(),
            fallback_mark: i64::try_from(self.ctx.bus.snapshot().0).unwrap_or(i64::MAX),
        };
        let eligibility = || self.tm_confirm_refusal();
        let confirm = self.tm_confirmation(
            &tm.challenges,
            p.confirmation.as_ref().map(ConfirmationToken::as_str),
            &eligibility,
        );
        let done = restore_to(
            &repo,
            &snapshot_id,
            &r.who,
            oplog_channel(channel),
            &confirm,
            &env,
        )
        .map_err(|e| restore_error(e, &confirm))?;
        serde_json::to_value(restore_result(done, self.requester_view(&r, channel)))
            .map_err(|_| ErrorObject::new(code::INTERNAL, "serialization"))
    }

    /// The one point of the scoped repo an id prefix names. Only this repo's points are read, so
    /// neither a match nor a candidate can be an id of another repo.
    fn point_for_prefix(&self, repo: &TmRepoHandle, text: &str) -> Result<String, ErrorObject> {
        let (points, operations) = {
            let oplog = repo.repo.oplog.lock().unwrap_or_else(|e| e.into_inner());
            let points = oplog
                .snapshots(&SnapshotFilter::default())
                .map_err(|_| ErrorObject::new(code::INTERNAL, "time machine unavailable"))?;
            (
                points,
                oplog
                    .operations(&OperationFilter::default())
                    .unwrap_or_default(),
            )
        };
        let events = self
            .ctx
            .control
            .event_history(EventsHistoryParams {
                repo_id: repo.repo.repo_id.clone(),
                worktree: None,
                after_seq: None,
                limit: Some(MAX_HISTORY_PAGE),
            })
            .unwrap_or_default();
        let ctx = CandidateContext {
            operations: &operations,
            events: &events,
            utc_offset_s: gitraptor_git::local_utc_offset_s(),
        };
        resolve_point_prefix_with(&points, text, &ctx).map_err(|e| match e {
            RestoreError::Ambiguous(data) => {
                ErrorObject::new(code::INVALID_PARAMS, "ambiguous prefix").with_data(data)
            }
            RestoreError::NotFound => not_found_id(),
            _ => ErrorObject::new(code::INTERNAL, "time machine unavailable"),
        })
    }

    /// `timemachine.timeline` (US-TMC-006): the whole repo's operations and Git events, oldest
    /// first, with their actor, protection and changed paths. A read: nothing is written, and
    /// neither commit messages nor contents are read (DS-US-TMC-006 T004). Not offered over MCP.
    fn tm_timeline(&self, request: &Request) -> Result<serde_json::Value, ErrorObject> {
        let p: TimelineParams = request.params()?;
        p.validate().map_err(tm_invalid)?;
        let named = self.named_worktree(p.worktree.as_deref())?;
        let Some(tm) = &self.ctx.time_machine else {
            return Err(ErrorObject::new(code::NOT_IMPLEMENTED, "no repo layer")
                .with_data(serde_json::json!({ "implemented_by": "US-TMC-006" })));
        };
        let repo = tm_scope_for(tm.backend.as_ref(), false, named.as_deref(), None)
            .map_err(scope_refused)?;
        let only_worktree = match &p.only_worktree {
            None => None,
            Some(raw) => {
                let folder = validate::client_path(raw).map_err(invalid)?;
                let other = tm.backend.repo_of(&folder).map_err(scope_refused)?;
                if other.repo.repo_id != repo.repo.repo_id {
                    return Err(scope_refused(ScopeError::ForeignWorktree));
                }
                Some(other.repo.worktree.to_string_lossy().into_owned())
            }
        };
        let now = now_ms();
        let since_ms =
            match p.since.as_deref() {
                None => None,
                Some(text) => {
                    let secs = parse_since(text).map_err(tm_invalid)?;
                    Some(now.saturating_sub(
                        i64::try_from(secs.saturating_mul(1000)).unwrap_or(i64::MAX),
                    ))
                }
            };
        let query = TimelineQuery {
            since_ms,
            agent: p.agent.as_deref().map(AgentFilter::parse),
            only_worktree,
            limit: usize::try_from(p.limit.unwrap_or(TIMELINE_DEFAULT_LIMIT)).unwrap_or(usize::MAX),
        };

        // The engine's side first: its history of the repo, the sessions that say who is who now
        // and, for the echo of GitRaptor's own operations, the raw events of each worktree.
        let history = self
            .ctx
            .control
            .event_history(EventsHistoryParams {
                repo_id: repo.repo.repo_id.clone(),
                // The page is of the worktree asked for: a filter applied after a full page
                // would find fewer entries than exist.
                worktree: query.only_worktree.clone(),
                after_seq: None,
                limit: Some(MAX_HISTORY_PAGE),
            })
            .ok();
        let sessions = self
            .ctx
            .control
            .sessions_list(SessionsListParams {
                repo_id: Some(repo.repo.repo_id.clone()),
                include_ended: true,
                limit: Some(MAX_SESSIONS_PAGE),
            })
            .ok();
        let actors = sessions
            .as_ref()
            .map(|(_, s)| SessionActors::from_sessions(s))
            .unwrap_or_default();
        let engine = history.map(|mut events| {
            // Whether the page was full is a fact of the page, before anything is removed from it.
            let history_full =
                events.len() >= usize::try_from(MAX_HISTORY_PAGE).unwrap_or(usize::MAX);
            let history_oldest_ms = events.iter().map(|e| e.observed_utc_ms).min();
            // A client without the capability cannot read `reset` (US-TMC-004).
            if !self.has(methods::CAP_GIT_RESET.name) {
                events.retain(|e| e.kind != GitEventKind::Reset);
            }
            let mut side = EngineSide {
                detection_available: sessions.as_ref().is_some_and(|(d, _)| *d),
                history_full,
                history_oldest_ms,
                ..EngineSide::default()
            };
            if let Some(deps) = &self.ctx.tm_engine {
                let registered = registered_worktrees(&repo.repo.common_dir).unwrap_or_default();
                let floor = deps.engine.generation_floor(&repo.repo.repo_id);
                for root in events.iter().map(|e| e.worktree.raw()) {
                    if side.raw.contains_key(root) {
                        continue;
                    }
                    let path = Path::new(root);
                    let Some(raw) = deps.engine.raw_events(&repo.repo.repo_id, path) else {
                        continue;
                    };
                    side.snapshot_keys
                        .insert(root.to_owned(), worktree_key(&registered, path, 0));
                    side.raw
                        .insert(root.to_owned(), RawSide { events: raw, floor });
                }
            }
            side.events = events;
            side
        });

        // The oplog only while the list is assembled: Git is read after it is let go.
        // The oplog is only read under its lock; the work on what was read happens after it.
        let read = {
            let oplog = repo.repo.oplog.lock().unwrap_or_else(|e| e.into_inner());
            let refs: &dyn SnapshotRefs = match repo.store.as_deref() {
                Some(store) => store,
                None => &AbsentStore,
            };
            OplogRead::read(&oplog, refs, &query)
        };
        let mut result = build_timeline_from(
            &read,
            &query,
            engine.as_ref(),
            &actors,
            (now, gitraptor_git::local_utc_offset_s()),
        );
        if let Some(engine) = &engine
            && result
                .entries
                .iter()
                .any(|e| matches!(e.origin, EntryOrigin::GitEvent { .. }))
        {
            // Trees and commits only: read from the repo's own Git folder, as the registry has it,
            // never through a worktree's `.git` (#223 I-02).
            let reader = RepoReader::open(&repo.repo.common_dir, &ReaderOptions::default()).ok();
            fill_files(
                &mut result,
                &engine.events,
                reader.as_ref().map(|r| r as &dyn PathsSource),
                PathsCache::shared(),
                FILES_BUDGET,
            );
        }
        if p.short_ids {
            let all = {
                let oplog = repo.repo.oplog.lock().unwrap_or_else(|e| e.into_inner());
                oplog
                    .snapshots(&SnapshotFilter::default())
                    .unwrap_or_default()
            };
            crate::timemachine::timeline::set_short_ids(&mut result, &all);
        }
        // The manual points exist only for a connection that declared it understands them.
        if !self.has(methods::CAP_TM_TIMELINE_MANUAL.name) {
            crate::timemachine::timeline::without_manual(&mut result);
        }
        // The inferred hint likewise (an unknown field breaks today's clients).
        if !self.has(methods::CAP_TM_TIMELINE_INFERRED.name) {
            crate::timemachine::timeline::without_inferred(&mut result);
        }
        serde_json::to_value(result).map_err(|_| ErrorObject::new(code::INTERNAL, "serialization"))
    }

    /// `timemachine.notices`: the interruption notices of the caller's worktree that no client
    /// received, each marked delivered on this connection's surface. Only through the scope
    /// gate (the worktree must be one the repo registers): an oplog is never opened by an id
    /// the client gives. Read and marked under the oplog's lock. Not offered over MCP.
    fn tm_notices(&self, request: &Request) -> Result<serde_json::Value, ErrorObject> {
        let p: NoticesParams = request.params()?;
        let channel = self.request_channel(p.surface)?;
        let named = self.named_worktree(p.worktree.as_deref())?;
        let Some(tm) = &self.ctx.time_machine else {
            return Err(ErrorObject::new(code::NOT_IMPLEMENTED, "no repo layer")
                .with_data(serde_json::json!({ "implemented_by": "US-TMC-019" })));
        };
        let repo = tm_scope_for(tm.backend.as_ref(), false, named.as_deref(), None)
            .map_err(scope_refused)?;
        let notices = {
            let mut log = repo.repo.oplog.lock().unwrap_or_else(|e| e.into_inner());
            crate::timemachine::notices::take_interruptions(
                &mut log,
                &repo.repo.worktree,
                oplog_channel(channel),
                now_ms(),
                &self.ctx.logger,
            )
        }
        .map_err(|_| ErrorObject::new(code::INTERNAL, "oplog unavailable"))?;
        serde_json::to_value(NoticesResult { notices })
            .map_err(|_| ErrorObject::new(code::INTERNAL, "serialization"))
    }

    /// A Time Machine command declared ahead of its story: strict
    /// parameters, the requester and, when the repo layer is wired, the
    /// scope and the ids are checked; then "not implemented". Nothing is
    /// recorded and nothing is touched.
    fn tm_command(
        &self,
        spec: &MethodSpec,
        request: &Request,
        story: &'static str,
    ) -> Result<serde_json::Value, ErrorObject> {
        let (worktree, surface, operation_id, snapshot_id) = match spec.name {
            methods::TM_UNDO => {
                let p: UndoParams = request.params()?;
                p.validate().map_err(tm_invalid)?;
                (p.worktree, p.surface, p.operation_id, None)
            }
            methods::TM_REDO => {
                let p: RedoParams = request.params()?;
                p.validate().map_err(tm_invalid)?;
                (p.worktree, p.surface, p.operation_id, None)
            }
            methods::TM_RESTORE => {
                let p: RestoreParams = request.params()?;
                p.validate().map_err(tm_invalid)?;
                (p.worktree, p.surface, None, Some(p.snapshot_id))
            }
            methods::TM_SNAPSHOT => {
                let p: SnapshotParams = request.params()?;
                (p.worktree, p.surface, None, None)
            }
            _ => {
                let p: TimelineParams = request.params()?;
                p.validate().map_err(tm_invalid)?;
                (p.worktree, None, None, None)
            }
        };
        let channel = self.request_channel(surface)?;
        let named = self.named_worktree(worktree.as_deref())?;
        let r = self.resolve()?;
        if matches!(spec.name, methods::TM_UNDO | methods::TM_RESTORE) {
            require_attributed(self.auth_channel(channel), r.who.is_agent())
                .map_err(scope_refused)?;
        }
        // SECURITY: a command that names no id skips scope resolution only because every branch
        // below answers NOT_IMPLEMENTED and touches nothing. The story that implements the
        // selectors must restore the scope, the allowlist and the requester's identity first.
        // Only a request that names an id has a repo to look it up in; the selectors stay with
        // their stories and are not scoped here.
        if (snapshot_id.is_some() || operation_id.is_some())
            && let Some(repo) = self.repo_for(self.auth_channel(channel), named.as_deref())
        {
            let repo = repo?;
            if let Some(id) = &snapshot_id
                && snapshot_in(&repo, id).is_none()
            {
                return Err(not_found_id());
            }
            if let Some(id) = &operation_id
                && operation_in(&repo, id).is_none()
            {
                return Err(not_found_id());
            }
        }
        Err(
            ErrorObject::new(code::NOT_IMPLEMENTED, "not implemented yet")
                .with_data(serde_json::json!({ "implemented_by": story })),
        )
    }
}

fn invalid(why: validate::Invalid) -> ErrorObject {
    use validate::Invalid;
    let reason = match why {
        Invalid::Empty => InvalidReason::Empty,
        Invalid::TooLong => InvalidReason::TooLong,
        Invalid::NotAbsolute => InvalidReason::NotAbsolute,
        Invalid::ControlCharacter => InvalidReason::ControlCharacter,
        Invalid::UncOrDevice => InvalidReason::UncOrDevice,
        Invalid::DeviceName => InvalidReason::DeviceName,
        Invalid::AlternateStream => InvalidReason::AlternateStream,
        Invalid::OutsideObserved => InvalidReason::OutsideObserved,
        Invalid::InvalidRef => InvalidReason::InvalidRef,
        Invalid::ReservedName => InvalidReason::ReservedName,
    };
    ErrorObject::new(code::INVALID_PARAMS, why.as_str()).with_data(InvalidData { reason })
}

fn rejected(reason: RepoRejection) -> ErrorObject {
    ErrorObject::new(code::REPO_REJECTED, "repo rejected").with_data(RepoRejectedData { reason })
}

/// The agent a registration declares, with its name validated (M7).
fn declared_agent(agent: &DeclaredAgent) -> Result<Agent, ErrorObject> {
    Ok(match agent {
        DeclaredAgent::ClaudeCode => Agent {
            kind: AgentKind::ClaudeCode,
            name: None,
        },
        DeclaredAgent::Other { name } => Agent {
            kind: AgentKind::Other,
            name: Some(validate::declared_agent_name(name).map_err(invalid)?),
        },
    })
}

fn registration_rejected(reason: RegistrationRejection) -> ErrorObject {
    ErrorObject::new(code::REGISTRATION_REJECTED, "registration rejected")
        .with_data(RegistrationRejectedData { reason })
}

/// A session id the caller names: the alphabet and bounds of an agent identifier.
fn checked_session_id(id: Option<String>) -> Result<Option<String>, ErrorObject> {
    match id {
        Some(id) if gitraptor_api::timemachine::check_agent_id(&id).is_err() => {
            Err(ErrorObject::new(
                code::INVALID_PARAMS,
                "session_id: invalid session identifier",
            ))
        }
        other => Ok(other),
    }
}

fn attribution_error(err: AttributionError) -> ErrorObject {
    match err {
        AttributionError::Rejected(data) => {
            ErrorObject::new(methods::ATTRIBUTION_REJECTED.code, "attribution rejected")
                .with_data(data)
        }
        AttributionError::Internal => ErrorObject::new(code::INTERNAL, "profile unavailable"),
    }
}

fn registration_error(err: RegistrationError) -> ErrorObject {
    match err {
        RegistrationError::Rejected(reason) => registration_rejected(reason),
        RegistrationError::Internal => ErrorObject::new(code::INTERNAL, "profile unavailable"),
    }
}

fn repo_command_error(err: RepoCommandError) -> ErrorObject {
    match err {
        RepoCommandError::UnknownRepo => rejected(RepoRejection::UnknownRepo),
        RepoCommandError::Internal => ErrorObject::new(code::INTERNAL, "profile unavailable"),
    }
}

/// The kebab-case wire text of a contract enum.
fn enum_text(value: &impl serde::Serialize) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn outcome_text(outcome: AuditOutcome) -> &'static str {
    match outcome {
        AuditOutcome::Accepted => "accepted",
        AuditOutcome::Rejected => "rejected",
        AuditOutcome::NotImplemented => "not-implemented",
        AuditOutcome::Applied => "applied",
        AuditOutcome::Cancelled => "cancelled",
        AuditOutcome::Failed => "failed",
        AuditOutcome::Expired => "expired",
        AuditOutcome::Changed => "changed",
        AuditOutcome::Used => "used",
    }
}

fn reason_text(reason: RefusalReason) -> &'static str {
    match reason {
        RefusalReason::AgentAncestry => "agent-ancestry",
        RefusalReason::SessionLeaderAgent => "session-leader-agent",
        RefusalReason::DaemonDescendant => "daemon-descendant",
        RefusalReason::NoControllingTerminal => "no-controlling-terminal",
        RefusalReason::IdentityUnverified => "identity-unverified",
        RefusalReason::NotAvailableToMcp => "not-available-to-mcp",
        RefusalReason::Unsupported => "unsupported",
        RefusalReason::WorktreeMismatch => "worktree-mismatch",
        RefusalReason::AgentMismatch => "agent-mismatch",
    }
}

/// A repo id as the profile makes them: short, hexadecimal and dashes.
fn valid_repo_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// The stable name of a hook prior failure for the log (never a path or an argument).
fn hook_prior_cause(cause: gitraptor_api::timemachine::HookPriorFailure) -> &'static str {
    use gitraptor_api::timemachine::HookPriorFailure as F;
    match cause {
        F::TimeLimit => "time-limit",
        F::NoSpace => "no-space",
        F::QuotaExceeded => "quota-exceeded",
        F::Discarded => "discarded",
        F::NoWorktree => "no-worktree",
        F::Unavailable => "unavailable",
        F::Internal => "internal",
    }
}

/// The repos of a snapshot in the shapes of a connection that did not accept
/// `observation.special-states`: `repo.add`, `engine.snapshot` and `scope.snapshot` all go
/// through here.
fn shape_special_states(accepted: bool, repos: &mut [gitraptor_api::messages::RepoView]) {
    if !accepted {
        repos
            .iter_mut()
            .for_each(gitraptor_api::messages::RepoView::without_special_states);
    }
}

/// Same as [`shape_special_states`] for `observation.worktree-origin`.
fn shape_worktree_origin(accepted: bool, repos: &mut [gitraptor_api::messages::RepoView]) {
    if !accepted {
        repos
            .iter_mut()
            .for_each(gitraptor_api::messages::RepoView::without_worktree_origin);
    }
}

/// Same as [`shape_special_states`] for `observation.change-attribution`.
fn shape_change_attribution(accepted: bool, repos: &mut [gitraptor_api::messages::RepoView]) {
    if !accepted {
        repos
            .iter_mut()
            .for_each(gitraptor_api::messages::RepoView::without_change_attribution);
    }
}

#[cfg(test)]
#[path = "conn_kept_total_tests.rs"]
mod kept_total_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_snapshot_drops_the_special_states_without_the_capability() {
        use gitraptor_api::messages::{
            BaseBranchView, BaseStatusView, ChangeCounts, DivergenceView, HeadView,
            OperationKindView, RepoStateView, RepoView, WorktreeStatus, WorktreeView,
        };
        let repo = || RepoView {
            repo_id: "r1".into(),
            state: RepoStateView::Observed,
            path: gitraptor_api::Untrusted::new("/r/.git"),
            base: BaseBranchView {
                name: None,
                status: BaseStatusView::Unconfirmed,
            },
            worktrees: vec![WorktreeView {
                path: gitraptor_api::Untrusted::new("/r"),
                main: true,
                admin_name: None,
                status: WorktreeStatus::Ready {
                    head: HeadView::Detached,
                    counts: ChangeCounts::default(),
                    changes: Vec::new(),
                    divergence: DivergenceView::NoCommits,
                },
                last_activity_utc_ms: None,
                last_activity_in_gap: false,
                detached_at: None,
                operation: Some(OperationKindView::Merge),
                unmerged_paths: 2,
                changes_actor: None,
                origin: None,
            }],
            fetched_utc_ms: None,
            tier: None,
            checked_utc_ms: None,
            kept_temps: None,
            prediction: None,
        };
        let mut old = [repo(), repo()];
        shape_special_states(false, &mut old);
        for r in &old {
            assert_eq!(r.worktrees[0].operation, None);
            assert_eq!(r.worktrees[0].unmerged_paths, 0);
        }
        let mut new = [repo()];
        shape_special_states(true, &mut new);
        assert_eq!(new[0], repo());
    }

    // `repo.add`, `engine.snapshot` and `scope.snapshot` all shape their repos through
    // `shape_change_attribution`; `worktree.state` goes through the outbox.
    #[test]
    fn a_connection_without_the_capability_never_sees_changes_actor() {
        use gitraptor_api::actor::Actor;
        use gitraptor_api::messages::{
            BaseBranchView, BaseStatusView, ChangeCounts, DivergenceView, HeadView, RepoStateView,
            RepoView, WorktreeStatus, WorktreeView,
        };
        let repo = || RepoView {
            repo_id: "r1".into(),
            state: RepoStateView::Observed,
            path: gitraptor_api::Untrusted::new("/r/.git"),
            base: BaseBranchView {
                name: None,
                status: BaseStatusView::Unconfirmed,
            },
            worktrees: vec![WorktreeView {
                path: gitraptor_api::Untrusted::new("/r"),
                main: true,
                admin_name: None,
                status: WorktreeStatus::Ready {
                    head: HeadView::Detached,
                    counts: ChangeCounts {
                        staged: 0,
                        unstaged: 1,
                        untracked: 0,
                    },
                    changes: Vec::new(),
                    divergence: DivergenceView::NoCommits,
                },
                last_activity_utc_ms: None,
                last_activity_in_gap: false,
                detached_at: None,
                operation: None,
                unmerged_paths: 0,
                changes_actor: Some(Actor::Unattributed),
                origin: None,
            }],
            fetched_utc_ms: None,
            tier: None,
            checked_utc_ms: None,
            kept_temps: None,
            prediction: None,
        };
        let mut old = [repo(), repo()];
        shape_change_attribution(false, &mut old);
        for r in &old {
            assert_eq!(r.worktrees[0].changes_actor, None);
        }
        let mut new = [repo()];
        shape_change_attribution(true, &mut new);
        assert_eq!(new[0], repo());
    }

    // ADR-GRP-016: a new code of a method that existed is a change of shape. A client without
    // `guard.recovery` keeps receiving the `INTERNAL` it always did, with no data.
    #[test]
    fn a_failed_step_is_internal_without_the_recovery_capability() {
        use gitraptor_api::guard::{GuardFailedData, GuardStep, ProtectionAfter};
        let data = GuardFailedData {
            step: GuardStep::FolderIdentity,
            protection: ProtectionAfter::InPlace,
        };
        let old = guard_failed(false, data.clone());
        assert_eq!(old.code, code::INTERNAL);
        assert!(old.data.is_none());
        let new = guard_failed(true, data.clone());
        assert_eq!(new.code, methods::GUARD_FAILED.code);
        assert_eq!(
            serde_json::from_value::<GuardFailedData>(new.data.unwrap()).unwrap(),
            data
        );
    }

    #[test]
    fn enum_texts_match_the_wire_form() {
        for outcome in [
            AuditOutcome::Accepted,
            AuditOutcome::Rejected,
            AuditOutcome::NotImplemented,
            AuditOutcome::Applied,
            AuditOutcome::Cancelled,
            AuditOutcome::Failed,
            AuditOutcome::Expired,
            AuditOutcome::Changed,
            AuditOutcome::Used,
        ] {
            assert_eq!(enum_text(&outcome), outcome_text(outcome));
        }
        for reason in [
            RefusalReason::AgentAncestry,
            RefusalReason::SessionLeaderAgent,
            RefusalReason::DaemonDescendant,
            RefusalReason::NoControllingTerminal,
            RefusalReason::IdentityUnverified,
            RefusalReason::NotAvailableToMcp,
            RefusalReason::Unsupported,
        ] {
            assert_eq!(enum_text(&reason), reason_text(reason));
        }
    }

    /// N7: path and scope refusals carry a typed reason in `data`, one per
    /// cause, besides the log text in `message`.
    #[test]
    fn invalid_path_and_scope_have_typed_reasons() {
        use validate::Invalid;
        let invalids = [
            Invalid::Empty,
            Invalid::TooLong,
            Invalid::NotAbsolute,
            Invalid::ControlCharacter,
            Invalid::UncOrDevice,
            Invalid::DeviceName,
            Invalid::AlternateStream,
            Invalid::OutsideObserved,
            Invalid::InvalidRef,
            Invalid::ReservedName,
        ];
        let reasons: Vec<InvalidReason> = invalids
            .iter()
            .map(|why| {
                let e = invalid(*why);
                assert_eq!(e.code, code::INVALID_PARAMS);
                serde_json::from_value::<InvalidData>(e.data.unwrap())
                    .unwrap()
                    .reason
            })
            .collect();
        assert_eq!(reasons, InvalidReason::ALL);
        let scopes = [
            ScopeError::NoWorkingFolder,
            ScopeError::NotObserved,
            ScopeError::NotAllowlisted,
            ScopeError::UnattributedOverMcp,
            ScopeError::ForeignWorktree,
        ];
        let reasons: Vec<ScopeRefusal> = scopes
            .iter()
            .map(|why| {
                let e = scope_refused(*why);
                assert_eq!(e.code, code::SCOPE_REFUSED);
                serde_json::from_value::<ScopeRefusedData>(e.data.unwrap())
                    .unwrap()
                    .reason
            })
            .collect();
        assert_eq!(reasons, ScopeRefusal::ALL);
    }
}
