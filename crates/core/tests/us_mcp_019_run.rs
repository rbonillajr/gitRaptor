//! US-MCP-019 T005 through the real channel: the `operation.run` result of a `create-worktree`
//! carries `created {path, branch}` for a connection that accepted `operation.create-worktree`,
//! and keeps the shape it had for one that did not (`OperationRunResult` denies unknown fields,
//! so an older client would fail to decode it, ⛔5.1).
//!
//! The daemon runs in this process over a temporary repo, profile and HOME (NFR-01) with the
//! production operations wiring; the base branch is confirmed in the profile's store before it
//! starts. The library client accepts every capability it knows when it connects; the raw
//! connection sends `hello` and accepts none. Waits end on the daemon's answers, with a deadline.
#![cfg(any(target_os = "macos", target_os = "linux"))]

mod common;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use common::TempProfile;
use gitraptor_api::catalog::Layer;
use gitraptor_api::messages::ClientKind;
use gitraptor_api::rpc::code;
use gitraptor_api::{PROTOCOL_VERSION, methods};
use gitraptor_core::channel::ChannelConfig;
use gitraptor_core::client::{Client, ClientError, socket_path};
use gitraptor_core::daemon::{
    Daemon, DaemonConfig, DaemonEnv, LogLimits, ShutdownHandle, StopCause,
};
use gitraptor_core::profile::ProfileDirs;
use gitraptor_core::timemachine::protected::OperationsWiring;
use gitraptor_git::RefName;
use gitraptor_policy::team::{Confirmed, ConfirmedFloor};
use gitraptor_testkit::Fixture;
use serde_json::{Value, json};

const DEADLINE: Duration = Duration::from_secs(30);

/// The keys `operation.run` has always answered for a full connection.
const FORMER_KEYS: [&str; 8] = [
    "changed_refs",
    "fast_path",
    "git_output",
    "layer",
    "operation_id",
    "outcome",
    "prior_snapshot_id",
    "requester",
];

struct Running {
    fx: Fixture,
    tp: TempProfile,
    handle: ShutdownHandle,
    join: Option<JoinHandle<gitraptor_core::daemon::StopReport>>,
}

fn canonical(p: &Path) -> PathBuf {
    p.canonicalize().unwrap()
}

/// A repo on `main` with a commit, observed, with `main` confirmed as the base, and the daemon
/// over it with the production wiring.
fn start() -> Running {
    let fx = Fixture::with_commit(&gitraptor_testkit::fixture::git_from_path());
    // The parent of the repos of the test must be private to its owner and not writable by others.
    std::fs::set_permissions(&fx.root, std::fs::Permissions::from_mode(0o755)).unwrap();
    let tp = TempProfile::new();
    {
        let mut profile = tp.open();
        let (entry, _) = profile
            .add_repo(&canonical(&fx.repo.join(".git")), None, 1)
            .unwrap();
        let (mut store, _) = profile.open_store(&entry.repo_id).unwrap();
        store
            .set_confirmed_team_baseline(&Confirmed {
                base_branch: RefName::new("main").unwrap(),
                floor: ConfirmedFloor::Absent,
            })
            .unwrap();
    }
    let vars = std::env::vars_os()
        .filter(|(key, _)| key != "HOME")
        .chain([("HOME".into(), fx.home.clone().into_os_string())]);
    let env = DaemonEnv::from_vars(vars);
    // The test process is not a terminal of the developer: the layer the daemon would fix is
    // `mcp`, which `test_layer_override` (debug builds only) turns into the cockpit's.
    let mut wiring = OperationsWiring::production();
    wiring.test_layer_override = Some(Layer::Cockpit);
    let daemon = Daemon::start(DaemonConfig {
        dirs: tp.dirs(),
        git: env.git_resolve_config(None),
        env,
        heartbeat: Duration::from_secs(3600),
        log: LogLimits::default(),
        stop_deadline: None,
        channel: ChannelConfig::default(),
        protected: None,
        operations: Some(wiring),
        tm_prior_layer: None,
        tiers: Default::default(),
        discovery: Default::default(),
        power: Default::default(),
        predict: Default::default(),
        tm_capture: Default::default(),
    })
    .unwrap();
    let handle = daemon.shutdown_handle();
    let join = std::thread::spawn(move || daemon.run());
    Running {
        fx,
        tp,
        handle,
        join: Some(join),
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(join) = self.join.take() {
            self.handle.request(StopCause::Signal("TERM"));
            let _ = join.join();
        }
    }
}

impl Running {
    fn params(&self, branch: &str) -> Value {
        json!({
            "operation": "create-worktree",
            "worktree": canonical(&self.fx.repo),
            "surface": "tui",
            "args": {"branch": branch},
        })
    }

    fn dirs(&self) -> ProfileDirs {
        self.tp.dirs()
    }
}

/// A raw JSON-RPC connection that sends `hello` and nothing else: it accepts no capability.
struct Raw {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
    next: u64,
}

impl Raw {
    fn connect(dirs: &ProfileDirs) -> Self {
        let start = Instant::now();
        let stream = loop {
            match UnixStream::connect(socket_path(dirs).expect("a socket path")) {
                Ok(s) => break s,
                Err(_) if start.elapsed() < DEADLINE => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(e) => panic!("the daemon never accepted: {e}"),
            }
        };
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        let reader = BufReader::new(stream.try_clone().unwrap());
        let mut raw = Self {
            stream,
            reader,
            next: 1,
        };
        let hello = raw.call(
            methods::HELLO,
            json!({"protocol": PROTOCOL_VERSION, "client": "cli", "client_version": "t"}),
        );
        assert!(hello.is_ok(), "hello: {hello:?}");
        raw
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value, (i64, Value)> {
        let id = self.next;
        self.next += 1;
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.stream.write_all(line.to_string().as_bytes()).unwrap();
        self.stream.write_all(b"\n").unwrap();
        loop {
            let mut answer = String::new();
            self.reader.read_line(&mut answer).unwrap();
            let answer: Value = serde_json::from_str(&answer).unwrap();
            if answer["id"] == id {
                return match answer.get("error") {
                    Some(e) => Err((e["code"].as_i64().unwrap(), e["data"].clone())),
                    None => Ok(answer["result"].clone()),
                };
            }
        }
    }

    /// `prepare` until the daemon has observed the repo (the scope is not refused any more).
    fn prepare_when_observed(&mut self, params: &Value) -> Result<Value, (i64, Value)> {
        let start = Instant::now();
        loop {
            match self.call(methods::OPERATION_PREPARE, params.clone()) {
                Err((c, _)) if c == code::SCOPE_REFUSED && start.elapsed() < DEADLINE => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                other => return other,
            }
        }
    }
}

/// A client that accepts what it knows (`operation.create-worktree` among it): prepare and run.
fn run_with_the_library_client(r: &Running, branch: &str) -> Value {
    let mut c = Client::connect(&r.dirs(), ClientKind::Cli, PROTOCOL_VERSION).unwrap();
    let start = Instant::now();
    let plan = loop {
        match c.call::<_, Value>(methods::OPERATION_PREPARE, r.params(branch)) {
            Err(ClientError::Rpc(e))
                if e.code == code::SCOPE_REFUSED && start.elapsed() < DEADLINE =>
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(ClientError::Rpc(e)) => panic!(
                "prepare of create-worktree: {} {:?} (the production arm is not served)",
                e.code, e.data
            ),
            Err(e) => panic!("{e}"),
            Ok(plan) => break plan,
        }
    };
    match c.call::<_, Value>(
        methods::OPERATION_RUN,
        json!({"plan_id": plan["plan_id"], "accepted_warnings": plan["warnings"]}),
    ) {
        Ok(done) => done,
        Err(ClientError::Rpc(e)) => panic!("run of create-worktree: {} {:?}", e.code, e.data),
        Err(e) => panic!("{e}"),
    }
}

#[test]
fn a_client_with_the_capability_gets_the_created_worktree_in_the_run_result() {
    let r = start();

    let done = run_with_the_library_client(&r, "feat/pagos");

    let folder = r.fx.root.join("repo-feat-pagos");
    assert_eq!(
        done["created"]["path"]["untrusted"].as_str(),
        folder.to_str(),
        "created.path is the canonical path Git received: {done}"
    );
    assert_eq!(
        done["created"]["branch"]["untrusted"], "feat/pagos",
        "created.branch is the short name: {done}"
    );
    assert!(folder.join(".git").is_file(), "the worktree exists");
    assert!(
        done["changed_refs"]
            .to_string()
            .contains("refs/heads/feat/pagos"),
        "{done}"
    );
}

/// ⛔5.1: without the capability the result is what it was, with no `created` key.
#[test]
fn without_the_capability_the_run_result_keeps_its_shape() {
    let r = start();
    let mut raw = Raw::connect(&r.dirs());

    let plan = raw
        .prepare_when_observed(&r.params("feat/pagos"))
        .unwrap_or_else(|(c, data)| {
            panic!("prepare of create-worktree: {c} {data} (the production arm is not served)")
        });
    let done = raw
        .call(
            methods::OPERATION_RUN,
            json!({"plan_id": plan["plan_id"], "accepted_warnings": plan["warnings"]}),
        )
        .unwrap_or_else(|(c, data)| panic!("run of create-worktree: {c} {data}"));

    assert!(
        done.get("created").is_none(),
        "a connection that did not accept operation.create-worktree must not get `created`: {done}"
    );
    let mut keys: Vec<&str> = done
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, FORMER_KEYS, "the shape it had: {done}");
    assert!(
        r.fx.root.join("repo-feat-pagos").join(".git").is_file(),
        "the worktree was created all the same"
    );
}
