//! W3 (DS-US-DSK-001 T003, § 9.4): the supervisor serves `repo_pick` and `repo_add` against the
//! fake daemon of `tests/support/fake_daemon.rs` (script "tienda", `script_tienda_add`).
//!
//! Every test goes through `EngineHub` (the real way a command reaches the supervisor):
//! `hub.pick` + `hub.send_pick` stand for the command and the folder dialog, `hub.repo_add` for
//! `repo_add`. A test that must reach the supervisor without the hub's gate sends the order with
//! `hub.send_pick(HubCmd::RepoAdd { … })`, with a token minted by `write_gate::admit`.
//!
//! `presence.os-factor` is not a capability the API registers, so the tests of the `os-factor`
//! mode wrap the real link: it delegates everything and overrides `accepted()` and `hello()`.
#![cfg(unix)]

#[path = "support/fake_daemon.rs"]
mod fake_daemon;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use fake_daemon::{FakeDaemon, script_tienda_add};
use gitraptor_api::Untrusted;
use gitraptor_api::display::must_escape;
use gitraptor_api::messages::{ConnectionProfile, HelloResult, RepoStateView};
use gitraptor_api::rpc::Notification;
use gitraptor_desktop::engine::link::{ConnectFailure, Connector, Link, LinkError};
use gitraptor_desktop::engine::supervisor::{HubCmd, Sink};
use gitraptor_desktop::engine::wire::{
    AddCommandDto, AddNotOffered, AddOutcome, AddRejection, ConnState, EngineMessage,
    RepoAddResultDto, RepoTargetDto, TargetNoneCause, TargetState,
};
use gitraptor_desktop::engine::write_gate::{
    CAP_OS_FACTOR, WriteKind, WriteMode, WriteToken, admit,
};
use gitraptor_desktop::engine::{EngineHub, PickRoute};
use serde_json::{Value, json};

const DEADLINE: Duration = Duration::from_secs(5);
const RAPTOR: &str = "/opt/raptor/raptor";

// ------------------------------------------------------------------------- the os-factor link

/// The real link of the fake, saying it accepted `presence.os-factor` and is of the desktop class.
struct FactorLink {
    inner: Box<dyn Link>,
    hello: HelloResult,
    accepted: Vec<String>,
}

impl Link for FactorLink {
    fn hello(&self) -> &HelloResult {
        &self.hello
    }
    fn call(&mut self, method: &str, params: Value) -> Result<Value, LinkError> {
        self.inner.call(method, params)
    }
    fn next(&mut self, timeout: Duration) -> Result<Option<(u64, Notification)>, LinkError> {
        self.inner.next(timeout)
    }
    fn daemon_exe(&self) -> Option<&Path> {
        self.inner.daemon_exe()
    }
    fn submit(&mut self, method: &str, params: Value) -> Result<u64, LinkError> {
        self.inner.submit(method, params)
    }
    fn settle(&mut self, id: u64) {
        self.inner.settle(id);
    }
    fn reply(&mut self, id: u64) -> Option<Result<Value, LinkError>> {
        self.inner.reply(id)
    }
    fn cancel(&mut self, id: u64) {
        self.inner.cancel(id);
    }
    fn accepted(&self) -> &[String] {
        &self.accepted
    }
}

struct FactorConnector(Box<dyn Connector>);

impl Connector for FactorConnector {
    fn connect(&mut self, start: bool) -> Result<Box<dyn Link>, ConnectFailure> {
        let inner = self.0.connect(start)?;
        let mut hello = inner.hello().clone();
        if !hello.methods.iter().any(|m| m == "connection.desktop") {
            hello.methods.push("connection.desktop".to_owned());
        }
        Ok(Box::new(FactorLink {
            inner,
            hello,
            accepted: vec![CAP_OS_FACTOR.to_owned()],
        }))
    }
}

// ------------------------------------------------------------------------------- the harness

struct Harness {
    hub: EngineHub,
    rx: Receiver<EngineMessage>,
    seen: Vec<EngineMessage>,
    daemon: Arc<FakeDaemon>,
}

fn tienda() -> Arc<FakeDaemon> {
    let daemon = FakeDaemon::start();
    daemon.script(script_tienda_add);
    daemon
}

impl Harness {
    fn start(daemon: &Arc<FakeDaemon>, factor: bool, raptor: Option<&str>) -> Self {
        let connector: Box<dyn Connector> = if factor {
            Box::new(FactorConnector(Box::new(daemon.connector())))
        } else {
            Box::new(daemon.connector())
        };
        let hub = EngineHub::new(connector, raptor.map(PathBuf::from));
        let (tx, rx) = mpsc::channel();
        hub.watch(Sink::Collect(tx));
        let mut h = Self {
            hub,
            rx,
            seen: Vec::new(),
            daemon: Arc::clone(daemon),
        };
        h.wait_live();
        h
    }

    /// A live session of the "tienda" daemon with the bundle's `raptor`.
    fn live(factor: bool) -> Self {
        Self::start(&tienda(), factor, Some(RAPTOR))
    }

    fn wait_for<T>(&mut self, what: &str, mut pick: impl FnMut(&EngineMessage) -> Option<T>) -> T {
        let deadline = Instant::now() + DEADLINE;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(message) => {
                    let found = pick(&message);
                    self.seen.push(message);
                    if let Some(found) = found {
                        return found;
                    }
                }
                Err(err) => {
                    let tail: Vec<&EngineMessage> = self.seen.iter().rev().take(6).collect();
                    panic!(
                        "waiting for {what}: the supervisor sent nothing more ({err}); \
                         last messages (newest first): {tail:?}"
                    );
                }
            }
        }
    }

    fn wait_live(&mut self) {
        self.wait_for("`conn live`", |m| {
            matches!(
                m,
                EngineMessage::Conn {
                    state: ConnState::Live,
                    ..
                }
            )
            .then_some(())
        });
    }

    fn wait_connection_lost(&mut self) {
        self.wait_for("`conn reconnecting` or `stopped`", |m| match m {
            EngineMessage::Conn {
                state: ConnState::Reconnecting { .. } | ConnState::Stopped { .. },
                ..
            } => Some(()),
            _ => None,
        });
    }

    /// Waits until the mode is `mode` (the supervisor writes it from its own thread).
    fn wait_mode(&self, mode: WriteMode) {
        let deadline = Instant::now() + DEADLINE;
        while self.hub.write_mode() != mode {
            assert!(
                Instant::now() < deadline,
                "the write mode is {:?}, expected {mode:?}",
                self.hub.write_mode()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// `repo_pick` with the folder dialog answering `path`.
    fn pick_folder(&self, path: &str) {
        assert!(
            matches!(self.hub.pick(None), Ok(PickRoute::Folder)),
            "repo_pick without candidateId must go to the folder dialog"
        );
        self.hub
            .send_pick(HubCmd::Pick {
                path: path.to_owned(),
            })
            .expect("the supervisor takes the pick");
    }

    /// `repo_pick` of a discovered candidate.
    fn pick_candidate(&self, id: &str) {
        assert!(
            matches!(self.hub.pick(Some(id.to_owned())), Ok(PickRoute::Candidate(ref c)) if c == id),
            "repo_pick with candidateId must go to the candidate"
        );
        self.hub
            .send_pick(HubCmd::PickCandidate {
                candidate_id: id.to_owned(),
            })
            .expect("the supervisor takes the pick");
    }

    fn wait_target(&mut self) -> RepoTargetDto {
        self.wait_for("a `repoTarget`", |m| match m {
            EngineMessage::RepoTarget { target } => Some(target.clone()),
            _ => None,
        })
    }

    fn pick_folder_target(&mut self, path: &str) -> RepoTargetDto {
        self.pick_folder(path);
        self.wait_target()
    }

    fn wait_none(&mut self) -> TargetNoneCause {
        self.wait_for("a `repoTargetNone`", |m| match m {
            EngineMessage::RepoTargetNone { cause } => Some(*cause),
            _ => None,
        })
    }

    fn wait_result(&mut self, target_id: &str) -> RepoAddResultDto {
        let id = target_id.to_owned();
        self.wait_for(
            &format!("the `repoAddResult` of {target_id}"),
            move |m| match m {
                EngineMessage::RepoAddResult { target_id, result } if *target_id == id => {
                    Some(result.clone())
                }
                _ => None,
            },
        )
    }

    /// Picks `path`, adds it and returns the result (an `os-factor` session).
    fn add_folder(&mut self, path: &str) -> RepoAddResultDto {
        let target = self.pick_folder_target(path);
        self.hub
            .repo_add(target.target_id.clone())
            .expect("an os-factor session admits repo_add");
        self.wait_result(&target.target_id)
    }

    /// Everything the supervisor was sent before this call has been handled when it returns: a
    /// second `watch` makes it resend the session to the new listener, after the earlier orders.
    fn settle(&self) {
        let (tx, rx) = mpsc::channel();
        self.hub.watch(Sink::Collect(tx));
        let deadline = Instant::now() + DEADLINE;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(EngineMessage::Session { .. }) => return,
                Ok(_) => {}
                Err(err) => panic!("the supervisor did not answer the second watch: {err}"),
            }
        }
    }

    fn repo_adds(&self) -> Vec<Value> {
        self.daemon.calls_of("repo.add")
    }

    /// The `candidateId`, name and path of each `discovered` message so far, in order.
    fn discovered(&self) -> Vec<Vec<(String, String, String)>> {
        self.seen
            .iter()
            .filter(|m| matches!(m, EngineMessage::Discovered { .. }))
            .map(|m| {
                let v = serde_json::to_value(m).unwrap();
                v["candidates"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|c| {
                        (
                            c["candidateId"].as_str().unwrap_or_default().to_owned(),
                            c["name"].as_str().unwrap().to_owned(),
                            c["path"].as_str().unwrap().to_owned(),
                        )
                    })
                    .collect()
            })
            .collect()
    }

    fn candidate_named(&self, name: &str) -> String {
        let all = self.discovered();
        let last = all.last().expect("a `discovered` message");
        let found = last.iter().find(|(_, n, _)| n == name);
        let (id, _, _) = found.unwrap_or_else(|| panic!("no candidate named {name}: {last:?}"));
        assert!(
            !id.is_empty(),
            "W3: every candidate must carry a non-empty candidateId"
        );
        id.clone()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.hub.shutdown();
    }
}

fn token() -> WriteToken {
    admit(WriteMode::OsFactor, WriteKind::PerAction, "repo_add").expect("os-factor admits")
}

fn offered(command: &str) -> AddCommandDto {
    AddCommandDto::Offered {
        command: command.to_owned(),
    }
}

/// A daemon whose `repo.add` always fails with `(code, data)`.
fn refusing(code: i64, data: Option<Value>) -> Arc<FakeDaemon> {
    let daemon = tienda();
    daemon.script(|s| s.add_refusal = Some((code, data)));
    daemon
}

fn add_result_with(code: i64, data: Option<Value>) -> RepoAddResultDto {
    let mut h = Harness::start(&refusing(code, data), true, Some(RAPTOR));
    h.add_folder("/w/nuevo")
}

// -------------------------------------------------------------------------------- scenarios

#[test]
fn a_picked_folder_becomes_a_target_with_its_locate_state() {
    let mut h = Harness::live(false);
    let nuevo = h.pick_folder_target("/w/nuevo");
    assert_eq!(
        (nuevo.name.as_str(), nuevo.path.as_str(), &nuevo.state),
        ("nuevo", "/w/nuevo", &TargetState::NotObserved),
        "W3: a folder the daemon does not observe is not-observed"
    );
    assert_eq!(
        nuevo.mode,
        WriteMode::CopyOnly,
        "W3: the target carries the mode of the session"
    );
    assert_eq!(
        nuevo.command,
        offered("'/opt/raptor/raptor' 'repo' 'add' '--' '/w/nuevo'"),
        "W3: the copy command is the bundle's raptor, repo add, `--` and the path"
    );
    assert!(
        h.daemon
            .calls_of("repo.locate")
            .contains(&json!({"path": "/w/nuevo"})),
        "W3: the supervisor must ask repo.locate with the picked path"
    );
    let tienda = h.pick_folder_target("/w/tienda");
    assert_eq!(
        tienda.state,
        TargetState::Observed {
            repo_id: "tienda".to_owned()
        },
        "W3: a folder of an observed repo is observed, with its repo id"
    );
    assert_ne!(
        nuevo.target_id, tienda.target_id,
        "W3: every pick gets its own target id"
    );
}

#[test]
fn a_cancelled_dialog_says_cancelled() {
    let mut h = Harness::live(false);
    h.hub
        .send_pick(HubCmd::PickCancelled {
            cause: TargetNoneCause::Cancelled,
        })
        .unwrap();
    assert_eq!(
        h.wait_none(),
        TargetNoneCause::Cancelled,
        "W3: a cancelled dialog answers repoTargetNone cancelled"
    );
}

#[test]
fn a_folder_inside_an_observed_repo_is_observed() {
    let mut h = Harness::live(false);
    let target = h.pick_folder_target("/w/tienda/src/lib");
    assert_eq!(
        target.state,
        TargetState::Observed {
            repo_id: "tienda".to_owned()
        },
        "W3: a subfolder of an observed repo is observed (repo.locate covers subfolders)"
    );
}

#[test]
fn a_candidate_id_resolves_to_its_raw_path_in_the_backend() {
    let mut h = Harness::live(false);
    let id = h.candidate_named("nuevo");
    assert!(
        !id.contains('/') && id.len() <= 128,
        "W3: the candidateId is an opaque id, not the path: {id}"
    );
    h.pick_candidate(&id);
    let target = h.wait_target();
    assert_eq!(
        (target.name.as_str(), &target.state),
        ("nuevo", &TargetState::NotObserved),
        "W3: the candidate resolves to its folder"
    );
    assert!(
        h.daemon
            .calls_of("repo.locate")
            .contains(&json!({"path": "/w/nuevo"})),
        "W3: repo.locate receives the raw path the backend kept for the candidate"
    );
}

#[test]
fn an_unknown_candidate_id_is_unknown_candidate() {
    let mut h = Harness::live(false);
    h.pick_candidate("c999999999");
    assert_eq!(
        h.wait_none(),
        TargetNoneCause::UnknownCandidate,
        "W3: a candidateId the backend never gave is unknown-candidate"
    );
    assert!(
        h.daemon.calls_of("repo.locate").is_empty(),
        "W3: an unknown candidate must not reach the daemon"
    );
}

#[test]
fn with_the_os_factor_repo_add_reaches_the_daemon_and_reports_added() {
    let mut h = Harness::live(true);
    let target = h.pick_folder_target("/w/nuevo");
    assert_eq!(
        target.mode,
        WriteMode::OsFactor,
        "W3: accepted presence.os-factor plus connection.desktop is os-factor"
    );
    h.hub
        .repo_add(target.target_id.clone())
        .expect("os-factor admits repo_add");
    assert_eq!(
        h.wait_result(&target.target_id),
        RepoAddResultDto::Added {
            repo_id: "nuevo".to_owned(),
            outcome: AddOutcome::New
        },
        "W3: repo.add answered new for /w/nuevo, so the result is added/new"
    );
    assert_eq!(
        h.repo_adds(),
        [json!({"path": "/w/nuevo"})],
        "W3: repo.add receives the raw path of the target, once"
    );
}

#[test]
fn a_not_a_repo_refusal_is_rejected_with_its_reason() {
    let mut h = Harness::live(true);
    assert_eq!(
        h.add_folder("/Users/x/Descargas"),
        RepoAddResultDto::Rejected {
            reason: AddRejection::NotARepo
        },
        "W3: REPO_REJECTED not-a-repo is rejected not-a-repo"
    );
    for (reason, expected) in [
        ("untrusted", AddRejection::Untrusted),
        ("unreadable", AddRejection::Unreadable),
        ("a-reason-from-the-future", AddRejection::Unreadable),
    ] {
        assert_eq!(
            add_result_with(-32013, Some(json!({ "reason": reason }))),
            RepoAddResultDto::Rejected { reason: expected },
            "W3: REPO_REJECTED {reason} maps to its reason (an unknown one to unreadable)"
        );
    }
    assert_eq!(
        add_result_with(-32602, None),
        RepoAddResultDto::Rejected {
            reason: AddRejection::NotARepo
        },
        "W3: INVALID_PARAMS is rejected not-a-repo"
    );
}

#[test]
fn without_the_capability_repo_add_never_reaches_the_daemon() {
    let mut h = Harness::live(false);
    let target = h.pick_folder_target("/w/nuevo");
    assert_eq!(
        h.hub.repo_add(target.target_id.clone()),
        Err(gitraptor_desktop::ipc::CommandError::PresenceUnavailable),
        "W3: without presence.os-factor repo_add answers presence-unavailable"
    );
    h.settle();
    assert!(
        h.repo_adds().is_empty(),
        "W3: without presence.os-factor repo.add must never reach the daemon"
    );
}

#[test]
fn the_supervisor_rechecks_the_mode_before_any_write_handler() {
    // M-02: an order with a token reaches the supervisor, but the connection is copy-only.
    let mut h = Harness::live(false);
    let target = h.pick_folder_target("/w/nuevo");
    h.hub
        .send_pick(HubCmd::RepoAdd {
            target_id: target.target_id.clone(),
            token: token(),
        })
        .unwrap();
    assert_eq!(
        h.wait_result(&target.target_id),
        RepoAddResultDto::PresenceUnavailable,
        "W3/M-02: the supervisor recalculates the mode and answers presence-unavailable"
    );
    assert!(
        h.repo_adds().is_empty(),
        "W3/M-02: no repo.add without the recalculated os-factor mode"
    );
    // The same on a restricted session: read-only.
    let daemon = tienda();
    daemon.script(|s| s.profile = ConnectionProfile::Mcp);
    let mut h = Harness::start(&daemon, true, Some(RAPTOR));
    h.hub
        .send_pick(HubCmd::RepoAdd {
            target_id: "t1".to_owned(),
            token: token(),
        })
        .unwrap();
    assert_eq!(
        h.wait_result("t1"),
        RepoAddResultDto::ReadOnly,
        "W3/M-02: a restricted session answers read-only"
    );
    assert!(h.repo_adds().is_empty());
}

#[test]
fn is_write_marks_repo_add() {
    let (tx, _rx) = mpsc::channel();
    assert!(
        HubCmd::RepoAdd {
            target_id: "t1".to_owned(),
            token: token()
        }
        .is_write(),
        "W3/M-02: RepoAdd is a write order"
    );
    for cmd in [
        HubCmd::Pick {
            path: "/w/x".to_owned(),
        },
        HubCmd::PickCandidate {
            candidate_id: "c1".to_owned(),
        },
        HubCmd::PickCancelled {
            cause: TargetNoneCause::Cancelled,
        },
        HubCmd::Retry { start: true },
        HubCmd::Open {
            repo_id: "tienda".to_owned(),
        },
        HubCmd::GuardBlocks {
            repo_id: "tienda".to_owned(),
        },
        HubCmd::Watch(Sink::Collect(tx)),
        HubCmd::Shutdown,
    ] {
        assert!(
            !cmd.is_write(),
            "W3/M-02: only RepoAdd writes, not {:?}",
            std::mem::discriminant(&cmd)
        );
    }
}

#[test]
fn a_restricted_session_drops_picks_and_adds() {
    let daemon = tienda();
    daemon.script(|s| s.profile = ConnectionProfile::Mcp);
    let h = Harness::start(&daemon, true, Some(RAPTOR));
    assert_eq!(
        h.hub.write_mode(),
        WriteMode::ReadOnly,
        "W3: a restricted session is read-only"
    );
    assert_eq!(
        h.hub.pick(None),
        Err(gitraptor_desktop::ipc::CommandError::ReadOnly),
        "W3: repo_pick of a restricted window is read-only"
    );
    h.hub
        .send_pick(HubCmd::Pick {
            path: "/w/nuevo".to_owned(),
        })
        .unwrap();
    h.hub
        .send_pick(HubCmd::PickCandidate {
            candidate_id: "c1".to_owned(),
        })
        .unwrap();
    h.hub
        .send_pick(HubCmd::RepoAdd {
            target_id: "t1".to_owned(),
            token: token(),
        })
        .unwrap();
    h.settle();
    let calls = h.daemon.calls();
    assert!(
        !calls
            .iter()
            .any(|(m, _)| m == "repo.locate" || m == "repo.add"),
        "W3: a restricted session must not locate or add: {calls:?}"
    );
}

#[test]
fn a_second_repo_add_of_the_same_target_is_expired() {
    let mut h = Harness::live(true);
    let target = h.pick_folder_target("/w/nuevo");
    h.hub.repo_add(target.target_id.clone()).unwrap();
    assert!(matches!(
        h.wait_result(&target.target_id),
        RepoAddResultDto::Added { .. }
    ));
    h.hub.repo_add(target.target_id.clone()).unwrap();
    assert_eq!(
        h.wait_result(&target.target_id),
        RepoAddResultDto::Expired,
        "W3/L-03: a target is used once; the second repo_add is expired"
    );
    assert_eq!(
        h.repo_adds().len(),
        1,
        "W3/L-03: repo.add is called once for one target"
    );
}

#[test]
fn a_new_pick_replaces_the_target() {
    let mut h = Harness::live(true);
    let first = h.pick_folder_target("/Users/x/Descargas");
    let second = h.pick_folder_target("/w/nuevo");
    assert_ne!(first.target_id, second.target_id);
    h.hub.repo_add(first.target_id.clone()).unwrap();
    assert_eq!(
        h.wait_result(&first.target_id),
        RepoAddResultDto::Expired,
        "W3: the replaced target is expired"
    );
    assert!(
        h.repo_adds().is_empty(),
        "W3: an expired target never reaches repo.add"
    );
    h.hub.repo_add(second.target_id.clone()).unwrap();
    assert!(
        matches!(
            h.wait_result(&second.target_id),
            RepoAddResultDto::Added { .. }
        ),
        "W3: the current target is added"
    );
}

#[test]
fn ids_are_never_reused_across_sessions() {
    let daemon = tienda();
    let mut h = Harness::start(&daemon, true, Some(RAPTOR));
    let first = h.pick_folder_target("/w/nuevo");
    daemon.stop();
    h.wait_connection_lost();
    daemon.restart();
    h.wait_live();
    let second = h.pick_folder_target("/w/nuevo");
    assert_ne!(
        first.target_id, second.target_id,
        "W3/L-02: a target id is never reused after a reconnection"
    );
    let all = h.discovered();
    assert!(all.len() >= 2, "a discovered list per session: {all:?}");
    let ids = |list: &Vec<(String, String, String)>| -> Vec<String> {
        list.iter().map(|(id, _, _)| id.clone()).collect()
    };
    let (before, after) = (ids(&all[0]), ids(all.last().unwrap()));
    assert!(
        !before.is_empty() && before.iter().all(|id| !after.contains(id)),
        "W3/L-02: candidate ids are never reused after a reconnection: {before:?} vs {after:?}"
    );
    h.hub.repo_add(first.target_id.clone()).unwrap();
    assert_eq!(
        h.wait_result(&first.target_id),
        RepoAddResultDto::Expired,
        "W3/L-02: an old target id of the webview must not hit another target"
    );
}

#[test]
fn a_relative_path_is_invalid_and_gets_no_command() {
    let mut h = Harness::live(true);
    let target = h.pick_folder_target("relative/dir");
    assert_eq!(
        target.state,
        TargetState::Invalid,
        "W3/L-02: a path that is not absolute is invalid"
    );
    assert_eq!(
        target.command,
        AddCommandDto::NotOffered {
            reason: AddNotOffered::Invalid
        },
        "W3/L-02: an invalid path gets no command"
    );
    h.hub.repo_add(target.target_id.clone()).unwrap();
    assert_eq!(
        h.wait_result(&target.target_id),
        RepoAddResultDto::Expired,
        "W3/L-02: an invalid target cannot be added"
    );
    assert!(h.repo_adds().is_empty());
}

#[test]
fn the_copy_command_quotes_the_bundle_raptor_and_the_path() {
    let mut h = Harness::live(false);
    let target = h.pick_folder_target("/w/it's mine");
    assert_eq!(
        target.command,
        offered("'/opt/raptor/raptor' 'repo' 'add' '--' '/w/it'\\''s mine'"),
        "W3: every argument single-quoted, a quote inside as '\\''"
    );
}

#[test]
fn the_copy_command_puts_double_dash_before_the_path() {
    let mut h = Harness::live(false);
    let target = h.pick_folder_target("/w/nuevo");
    let AddCommandDto::Offered { command } = target.command else {
        panic!("W3: /w/nuevo gets a command");
    };
    assert!(
        command.ends_with("'repo' 'add' '--' '/w/nuevo'"),
        "W3: `--` must come right before the path: {command}"
    );
}

#[test]
fn without_a_raptor_the_command_is_not_offered() {
    let mut h = Harness::start(&tienda(), false, None);
    let target = h.pick_folder_target("/w/nuevo");
    assert_eq!(
        target.command,
        AddCommandDto::NotOffered {
            reason: AddNotOffered::RaptorUnknown
        },
        "W3: with no raptor to name, the command is not offered (raptor-unknown)"
    );
}

#[test]
fn hostile_folder_names_get_no_command() {
    let mut h = Harness::live(false);
    for name in [
        "\u{1b}]52;c;QUJD\u{7}",
        "ab\u{202e}cd",
        "ab\u{2028}cd",
        "a\nb",
    ] {
        let target = h.pick_folder_target(&format!("/w/{name}"));
        assert_eq!(
            target.command,
            AddCommandDto::NotOffered {
                reason: AddNotOffered::UnsafeText
            },
            "W3/V6: a folder named {name:?} must get no command (unsafe-text)"
        );
        assert!(
            !target.name.chars().any(must_escape) && !target.path.chars().any(must_escape),
            "W3/V6: the name and path shown must be escaped: {target:?}"
        );
    }
    let spaced = h.pick_folder_target("/w/my project");
    assert!(
        matches!(spaced.command, AddCommandDto::Offered { .. }),
        "W3: spaces and quotes are quoted, not refused"
    );
}

#[test]
fn the_raw_path_never_reaches_the_webview() {
    let daemon = tienda();
    let hostile = "/w/\u{1b}[31mrojo\u{202e}";
    daemon.script(|s| {
        s.candidates[0].path = hostile.to_owned();
        s.candidates[0].name = "rojo".to_owned();
    });
    let mut h = Harness::start(&daemon, false, Some(RAPTOR));
    let id = h.candidate_named("rojo");
    h.pick_candidate(&id);
    let target = h.wait_target();
    assert!(
        h.daemon
            .calls_of("repo.locate")
            .contains(&json!({ "path": hostile })),
        "W3: the backend works with the raw path"
    );
    assert!(
        !target.path.chars().any(must_escape) && !target.name.chars().any(must_escape),
        "W3/SEC-12: the path and name of the target are escaped: {target:?}"
    );
    for message in &h.seen {
        let text = serde_json::to_string(message).unwrap();
        assert!(
            !text.contains('\u{202e}') && !text.contains(hostile),
            "W3/SEC-12: the raw path reached the webview in {text}"
        );
    }
}

// ---------------------------------------------------------------------------- the refusals

#[test]
fn no_controlling_terminal_is_presence_unavailable() {
    for reason in ["no-controlling-terminal", "unsupported"] {
        assert_eq!(
            add_result_with(-32003, Some(json!({ "reason": reason }))),
            RepoAddResultDto::PresenceUnavailable,
            "W3: RESERVED_REFUSED {reason} is presence-unavailable"
        );
    }
}

#[test]
fn agent_ancestry_is_refused() {
    for data in [
        Some(json!({"reason": "agent-ancestry"})),
        Some(json!({"reason": "worktree-mismatch"})),
        None,
    ] {
        assert_eq!(
            add_result_with(-32003, data.clone()),
            RepoAddResultDto::Refused,
            "W3: RESERVED_REFUSED with {data:?} is refused"
        );
    }
}

#[test]
fn an_unknown_refusal_is_failed_not_presence_unavailable() {
    for (code, data) in [
        (-32050, None),
        (-32603, Some(json!({"reason": "no-controlling-terminal"}))),
    ] {
        assert_eq!(
            add_result_with(code, data.clone()),
            RepoAddResultDto::Failed,
            "W3: error {code} {data:?} must be failed, never presence-unavailable or success"
        );
    }
}

// -------------------------------------------------------------------------- reconnection

#[test]
fn a_reconnection_resets_the_mode_to_read_only_before_the_next_session() {
    let daemon = tienda();
    let mut h = Harness::start(&daemon, true, Some(RAPTOR));
    assert_eq!(
        h.hub.write_mode(),
        WriteMode::OsFactor,
        "W3: the live session is os-factor"
    );
    daemon.stop();
    h.wait_connection_lost();
    h.wait_mode(WriteMode::ReadOnly);
    assert_eq!(
        h.hub.repo_add("t1".to_owned()),
        Err(gitraptor_desktop::ipc::CommandError::ReadOnly),
        "W3/L-01: while reconnecting repo_add is read-only, not queued with the old mode"
    );
    daemon.restart();
    h.wait_live();
    assert_eq!(
        h.hub.write_mode(),
        WriteMode::OsFactor,
        "W3: the next session sets its own mode"
    );
}

#[test]
fn a_reconnection_drops_the_target() {
    let daemon = tienda();
    let mut h = Harness::start(&daemon, true, Some(RAPTOR));
    let target = h.pick_folder_target("/w/nuevo");
    daemon.stop();
    h.wait_connection_lost();
    daemon.restart();
    h.wait_live();
    h.hub.repo_add(target.target_id.clone()).unwrap();
    assert_eq!(
        h.wait_result(&target.target_id),
        RepoAddResultDto::Expired,
        "W3/L-01: the target does not survive the connection"
    );
    assert!(h.repo_adds().is_empty());
}

#[test]
fn orders_outside_a_session_are_refused_not_deferred() {
    let daemon = tienda();
    let mut h = Harness::start(&daemon, true, Some(RAPTOR));
    daemon.stop();
    h.wait_connection_lost();
    h.hub
        .send_pick(HubCmd::Pick {
            path: "/w/nuevo".to_owned(),
        })
        .unwrap();
    assert_eq!(
        h.wait_none(),
        TargetNoneCause::NoSession,
        "W3/L-01: a pick outside a session is no-session"
    );
    h.hub
        .send_pick(HubCmd::PickCandidate {
            candidate_id: "c1".to_owned(),
        })
        .unwrap();
    assert_eq!(h.wait_none(), TargetNoneCause::NoSession);
    h.hub
        .send_pick(HubCmd::RepoAdd {
            target_id: "t1".to_owned(),
            token: token(),
        })
        .unwrap();
    assert_eq!(
        h.wait_result("t1"),
        RepoAddResultDto::ReadOnly,
        "W3/L-01: a repo_add outside a session is read-only"
    );
    daemon.restart();
    h.wait_live();
    h.settle();
    let calls = daemon.calls();
    assert!(
        !calls
            .iter()
            .any(|(m, _)| m == "repo.locate" || m == "repo.add"),
        "W3/L-01: nothing is deferred to the next session: {calls:?}"
    );
    assert!(
        !h.seen
            .iter()
            .any(|m| matches!(m, EngineMessage::RepoTarget { .. })),
        "W3/L-01: no target comes out of an order made outside a session"
    );
}

// ---------------------------------------------------------------- the five seconds, the terminal

#[test]
fn a_second_repo_add_within_five_seconds_is_expired() {
    let mut h = Harness::live(true);
    assert!(matches!(
        h.add_folder("/w/nuevo"),
        RepoAddResultDto::Added { .. }
    ));
    // A new target of another folder, asked right away.
    assert_eq!(
        h.add_folder("/Users/x/Descargas"),
        RepoAddResultDto::Expired,
        "W3/L-03: a repo.add less than 5 s after the previous one is expired"
    );
    assert_eq!(
        h.repo_adds().len(),
        1,
        "W3/L-03: the second repo.add never reaches the daemon"
    );
}

#[test]
fn a_repo_added_by_the_terminal_turns_the_target_observed() {
    let daemon = tienda();
    let mut h = Harness::start(&daemon, false, Some(RAPTOR));
    let target = h.pick_folder_target("/w/nuevo");
    assert_eq!(target.state, TargetState::NotObserved);
    // The terminal adds the repo: the daemon now locates it and publishes the observation.
    daemon.script(|s| {
        s.locate_extra
            .insert("/w/nuevo".to_owned(), "nuevo".to_owned());
    });
    let data = gitraptor_api::messages::RepoObservationData {
        repo_id: "nuevo".to_owned(),
        observed: true,
        state: RepoStateView::Observed,
        path: Untrusted::new("/w/nuevo/.git"),
    };
    assert!(
        daemon.push_global_event(6, "repo.observation", &data),
        "no connection to push on"
    );
    let id = target.target_id.clone();
    let observed = h.wait_for("the target turned observed", move |m| match m {
        EngineMessage::RepoTarget { target } if target.target_id == id => Some(target.clone()),
        _ => None,
    });
    assert_eq!(
        observed.state,
        TargetState::Observed {
            repo_id: "nuevo".to_owned()
        },
        "W3: a repo added by the terminal passes the same target to observed"
    );
}
