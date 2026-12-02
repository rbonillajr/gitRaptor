//! TS-CKP-007 (CKP007-001 to -012): `refs.list` and `log.page` asked of a real daemon
//! (in-process) over a raw connection: the contract, the parameter validation, the branches, the
//! pages and their cursors, reachability, filters, limits, cancellation and queue, the repo
//! states, no execution of repo programs, no secrets outside the answer and the log lines.
//! A temporary profile and temporary repos (NFR-01). No fixed waits: each test waits on the
//! answer or the state that proves the fact.
#![cfg(any(target_os = "macos", target_os = "linux"))]
#![allow(dead_code)]

mod common;

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use common::TempProfile;
use gitraptor_api::PROTOCOL_VERSION;
use gitraptor_api::event::RESERVED_AUDIT;
use gitraptor_api::messages::ClientKind;
use gitraptor_api::methods;
use gitraptor_api::rpc::code;
use gitraptor_api::scope::{Scope, ScopeSnapshot};
use gitraptor_core::channel::{ChannelConfig, EventBus, QueryGate};
use gitraptor_core::client::{Client, ClientError, socket_path};
use gitraptor_core::daemon::{
    Daemon, DaemonConfig, DaemonEnv, LogLimits, ShutdownHandle, StopCause, StopReport,
};
use gitraptor_core::predict::{PredictConfig, PredictMerger};
use gitraptor_git::RefName;
use gitraptor_policy::team::{Confirmed, ConfirmedFloor};
use gitraptor_testkit::Fixture;
use gitraptor_testkit::canary::Canary;
use serde_json::{Value, json};

// ------------------------------------------------------------------------------ the daemon

const DEADLINE: Duration = Duration::from_secs(30);
const QUERY_BUSY: i64 = -33120;
const QUERY_CANCELLED: i64 = -33121;
const NEW_METHODS: [&str; 2] = [methods::REFS_LIST, methods::LOG_PAGE];
const SUBJECT: &str = "fix: rounding in invoices";
const AUTHOR: &str = "claude-1";
const EMAIL: &str = "claude-1@canary.invalid";

/// `registration.register` takes the caller's working folder: the process folder is borrowed one
/// test at a time.
static CWD: Mutex<()> = Mutex::new(());

fn git() -> PathBuf {
    gitraptor_testkit::fixture::git_from_path()
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap()
}

struct Running {
    handle: ShutdownHandle,
    join: Option<JoinHandle<StopReport>>,
    bus: Arc<EventBus>,
}

impl Running {
    fn start(tp: &TempProfile) -> Self {
        Self::start_with(tp, None)
    }

    /// `deadline`: the deadline of the diff queries of this daemon (debug builds only).
    fn start_with(tp: &TempProfile, deadline: Option<Duration>) -> Self {
        Self::start_with_gate(tp, deadline, None)
    }

    /// `gate`: holds the query pool thread before each job until the test opens it.
    fn start_with_gate(
        tp: &TempProfile,
        deadline: Option<Duration>,
        gate: Option<QueryGate>,
    ) -> Self {
        let env = DaemonEnv::from_vars(std::env::vars_os());
        let config = DaemonConfig {
            dirs: tp.dirs(),
            git: env.git_resolve_config(None),
            env,
            heartbeat: Duration::from_secs(3600),
            log: LogLimits::default(),
            stop_deadline: None,
            channel: ChannelConfig {
                test_diff_deadline: deadline,
                test_query_gate: gate,
                ..Default::default()
            },
            protected: None,
            operations: None,
            tm_prior_layer: None,
            tiers: Default::default(),
            discovery: Default::default(),
            power: Default::default(),
            predict: PredictConfig {
                merger: PredictMerger::InProcess,
            },
            tm_capture: Default::default(),
        };
        let daemon = Daemon::start(config).unwrap();
        let handle = daemon.shutdown_handle();
        let bus = daemon.events();
        let join = std::thread::spawn(move || daemon.run());
        Self {
            handle,
            join: Some(join),
            bus,
        }
    }

    fn marker(&self) -> u64 {
        self.bus
            .publish(RESERVED_AUDIT, json!({"n": 1}), None, |_| {})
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

// ------------------------------------------------------------------------------ the wire

struct Raw {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
    line: String,
    next_id: u64,
    answers: HashMap<u64, Value>,
    order: Vec<u64>,
    notes: VecDeque<Value>,
    log: Vec<String>,
}

impl Raw {
    fn open(tp: &TempProfile, client: &str) -> Self {
        let path = socket_path(&tp.dirs()).unwrap();
        let start = Instant::now();
        let stream = loop {
            match UnixStream::connect(&path) {
                Ok(stream) => break stream,
                Err(err) => {
                    assert!(
                        start.elapsed() < DEADLINE,
                        "the daemon never listened: {err}"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        };
        let reader = BufReader::new(stream.try_clone().unwrap());
        let mut raw = Self {
            stream,
            reader,
            line: String::new(),
            next_id: 1,
            answers: HashMap::new(),
            order: Vec::new(),
            notes: VecDeque::new(),
            log: Vec::new(),
        };
        let hello = raw.call(
            methods::HELLO,
            json!({"protocol": PROTOCOL_VERSION, "client": client, "client_version": "t"}),
        );
        assert!(hello.get("error").is_none(), "hello: {hello}");
        raw
    }

    fn cli(tp: &TempProfile) -> Self {
        Self::open(tp, "cli")
    }

    fn write(&mut self, requests: &[(&str, Value)]) -> Vec<u64> {
        let mut out = String::new();
        let mut ids = Vec::new();
        for (method, params) in requests {
            let id = self.next_id;
            self.next_id += 1;
            ids.push(id);
            out.push_str(
                &json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
                    .to_string(),
            );
            out.push('\n');
        }
        self.stream.write_all(out.as_bytes()).unwrap();
        ids
    }

    fn read_value(&mut self, timeout: Duration) -> Option<Value> {
        let start = Instant::now();
        loop {
            let left = timeout.saturating_sub(start.elapsed());
            if left.is_zero() {
                return None;
            }
            self.stream.set_read_timeout(Some(left)).unwrap();
            match self.reader.read_line(&mut self.line) {
                Ok(0) => panic!("the daemon closed the connection"),
                Ok(_) if self.line.ends_with('\n') => {
                    let text = std::mem::take(&mut self.line);
                    let value: Value = serde_json::from_str(&text).unwrap();
                    self.log.push(text);
                    return Some(value);
                }
                Ok(_) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(e) => panic!("read: {e}"),
            }
        }
    }

    fn pump(&mut self, timeout: Duration) -> bool {
        let Some(value) = self.read_value(timeout) else {
            return false;
        };
        match value["id"].as_u64() {
            Some(id) if value.get("method").is_none() => {
                self.order.push(id);
                self.answers.insert(id, value);
            }
            _ => self.notes.push_back(value),
        }
        true
    }

    fn answer(&mut self, id: u64) -> Value {
        let start = Instant::now();
        loop {
            if let Some(v) = self.answers.remove(&id) {
                return v;
            }
            let left = DEADLINE.saturating_sub(start.elapsed());
            assert!(self.pump(left), "no answer to request {id}");
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.write(&[(method, params)])[0];
        self.answer(id)
    }
}

fn code_of(answer: &Value) -> Option<i64> {
    answer["error"]["code"].as_i64()
}

fn subscribe_global(raw: &mut Raw) {
    let snap = raw.call(methods::SCOPE_SNAPSHOT, json!({"scope": Scope::Global}));
    assert!(snap.get("error").is_none(), "{snap}");
    let snap: ScopeSnapshot = serde_json::from_value(snap["result"].clone()).unwrap();
    let sub = raw.call(
        methods::SCOPE_SUBSCRIBE,
        json!({"scope": Scope::Global, "from_seq": snap.scope_seq() + 1, "run_id": snap.run_id()}),
    );
    assert!(sub.get("error").is_none(), "{sub}");
}

fn until_event(raw: &mut Raw, marker: u64) {
    let start = Instant::now();
    loop {
        let seen = raw
            .log
            .iter()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .any(|v| {
                v["method"] == methods::NOTIFY_SCOPE_EVENT
                    && v["params"]["event"]["seq"].as_u64() >= Some(marker)
            });
        if seen {
            return;
        }
        assert!(
            start.elapsed() < DEADLINE,
            "the stream never brought event {marker}"
        );
        raw.pump(Duration::from_millis(100));
    }
}

// ------------------------------------------------------------------------------ the repo

struct Env {
    tp: TempProfile,
    repo_id: String,
}

/// The repo known to a temporary profile, with `main` as its confirmed base.
fn env_with(fx: &Fixture) -> Env {
    let tp = TempProfile::new();
    let repo_id = {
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
        entry.repo_id
    };
    Env { tp, repo_id }
}

fn rev_of(fx: &Fixture, spec: &str) -> String {
    fx.git(&["rev-parse", spec]).trim().to_owned()
}

/// One commit of an imported branch.
struct C {
    summary: String,
    author: String,
}

fn c(summary: &str, author: &str) -> C {
    C {
        summary: summary.into(),
        author: author.into(),
    }
}

/// A branch `branch` that shares no history with `main`, one commit per entry, oldest first and
/// one second apart, written with `git fast-import` so thousands cost no process each.
fn import(fx: &Fixture, branch: &str, commits: &[C]) {
    let mut stream: Vec<u8> = Vec::new();
    for (i, k) in commits.iter().enumerate() {
        let t = 1_700_000_000 + i as i64;
        stream.extend_from_slice(
            format!(
                "commit refs/heads/{branch}\nauthor {} <a@example.com> {t} +0000\ncommitter T <t@example.com> {t} +0000\ndata {}\n{}\n",
                k.author,
                k.summary.len(),
                k.summary
            )
            .as_bytes(),
        );
        if i == 0 {
            stream.extend_from_slice(b"M 644 inline f.txt\ndata 2\nf\n");
        }
        stream.push(b'\n');
    }
    let mut child = fx
        .git_command(&fx.repo, &["fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&stream).unwrap();
    assert!(child.wait().unwrap().success(), "fast-import failed");
}

fn numbered(n: usize, prefix: &str) -> Vec<C> {
    (0..n).map(|i| c(&format!("{prefix} {i}"), "A")).collect()
}

struct Rich {
    fx: Fixture,
    e: Env,
    feat: PathBuf,
    solo: PathBuf,
}

/// The repo of the DS § 9.3: `feat` (2 commits ahead of `main`, tracking `origin/feat`, which is
/// 1 commit ahead of `main`) and `solo` checked out in linked worktrees, the loose branches
/// `feat-pagos`, `feat-pagos-v2` and `loose`, and `work` with the planted commits.
fn populate(fx: &Fixture) -> (PathBuf, PathBuf) {
    for b in ["feat-pagos", "feat-pagos-v2", "loose", "feat", "solo"] {
        fx.git(&["branch", b]);
    }
    fx.git(&["checkout", "-q", "-b", "work"]);
    fx.git(&[
        "commit",
        "-q",
        "--allow-empty",
        "--author",
        &format!("{AUTHOR} <{EMAIL}>"),
        "-m",
        SUBJECT,
    ]);
    fx.git(&[
        "commit",
        "-q",
        "--allow-empty",
        "--author",
        "Ana Pérez <ana@canary.invalid>",
        "-m",
        "chore: odd .*[( chars",
    ]);
    fx.git(&["checkout", "-q", "main"]);
    let feat = canonical(&fx.add_worktree("feat", "feat"));
    let solo = canonical(&fx.add_worktree("solo", "solo"));
    fx.git_in(&feat, &["commit", "-q", "--allow-empty", "-m", "local 1"]);
    fx.git_in(&feat, &["commit", "-q", "--allow-empty", "-m", "local 2"]);
    let tree = rev_of(fx, "main^{tree}");
    let remote = fx
        .git(&["commit-tree", &tree, "-p", "main", "-m", "remote only"])
        .trim()
        .to_owned();
    fx.git(&["update-ref", "refs/remotes/origin/feat", &remote]);
    fx.git(&["config", "branch.feat.remote", "origin"]);
    fx.git(&["config", "branch.feat.merge", "refs/heads/feat"]);
    (feat, solo)
}

fn rich() -> Rich {
    let fx = Fixture::with_commit(&git());
    let (feat, solo) = populate(&fx);
    let e = env_with(&fx);
    Rich { fx, e, feat, solo }
}

fn simple(build: impl FnOnce(&Fixture)) -> (Fixture, Env) {
    let fx = Fixture::with_commit(&git());
    build(&fx);
    let e = env_with(&fx);
    (fx, e)
}

// ------------------------------------------------------------------------------ the calls

fn refs_params(e: &Env, filter: Option<&str>) -> Value {
    let mut p = json!({"repo_id": e.repo_id});
    if let Some(f) = filter {
        p["name_contains"] = json!(f);
    }
    p
}

fn log_params(e: &Env, rev: &str) -> Value {
    json!({"repo_id": e.repo_id, "rev": {"ref": rev}})
}

fn with(mut params: Value, key: &str, value: Value) -> Value {
    params[key] = value;
    params
}

fn state_of(result: &Value) -> &str {
    result["outcome"]["state"].as_str().unwrap_or("")
}

/// Asks until the repo is observed (the answer is not `repo-unavailable`) and `done` holds on the
/// result. An error answer fails at once: it means the daemon does not serve the method.
fn ask_until(raw: &mut Raw, method: &str, params: &Value, done: impl Fn(&Value) -> bool) -> Value {
    let start = Instant::now();
    loop {
        let answer = raw.call(method, params.clone());
        assert!(
            answer.get("error").is_none(),
            "the daemon does not serve {method}: {answer}"
        );
        let result = answer["result"].clone();
        if state_of(&result) != "repo-unavailable" && done(&result) {
            return result;
        }
        assert!(
            start.elapsed() < DEADLINE,
            "{method} never gave the expected answer: {result}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The outcome of a `log.page` once the repo is observed; it must be a page.
fn page(raw: &mut Raw, params: &Value) -> Value {
    let result = ask_until(raw, methods::LOG_PAGE, params, |_| true);
    assert_eq!(state_of(&result), "page", "expected a page: {result}");
    result["outcome"].clone()
}

fn restart_reason(raw: &mut Raw, params: &Value) -> String {
    let answer = raw.call(methods::LOG_PAGE, params.clone());
    assert!(
        answer.get("error").is_none(),
        "the daemon does not serve log.page: {answer}"
    );
    assert_eq!(
        state_of(&answer["result"]),
        "restart",
        "expected a restart: {answer}"
    );
    answer["result"]["outcome"]["reason"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn oids(outcome: &Value) -> Vec<String> {
    outcome["commits"]
        .as_array()
        .unwrap_or_else(|| panic!("no commits in {outcome}"))
        .iter()
        .map(|c| c["oid"].as_str().unwrap().to_owned())
        .collect()
}

/// Follows the cursors of `params` to the last page; returns every page outcome.
fn walk(raw: &mut Raw, params: &Value) -> Vec<Value> {
    let mut pages = Vec::new();
    let mut p = params.clone();
    loop {
        let outcome = page(raw, &p);
        let more = outcome["has_more"].as_bool().unwrap();
        let cursor = outcome["next_cursor"].as_str().map(str::to_owned);
        pages.push(outcome);
        if !more {
            assert!(
                pages.last().unwrap().get("next_cursor").is_none(),
                "the last page must carry no cursor"
            );
            return pages;
        }
        let cursor = cursor.expect("a page with has_more must carry a cursor");
        p = with(params.clone(), "cursor", json!(cursor));
        assert!(pages.len() < 200, "the cursors never end");
    }
}

/// Waits until the engine publishes the repo as observed with `worktrees` worktrees; with
/// `counted`, every linked worktree has its ahead/behind counted.
fn wait_repo(raw: &mut Raw, e: &Env, worktrees: usize, counted: bool) -> Value {
    let start = Instant::now();
    loop {
        let snap = raw.call(methods::ENGINE_SNAPSHOT, json!({}));
        let view = snap["result"]["repos"]
            .as_array()
            .and_then(|r| r.iter().find(|r| r["repo_id"] == e.repo_id.as_str()))
            .cloned();
        if let Some(view) = view {
            let list = view["worktrees"].as_array().cloned().unwrap_or_default();
            let ready = view["state"] == "observed"
                && list.len() == worktrees
                && (!counted
                    || list.iter().filter(|w| w["main"] == false).all(|w| {
                        w["status"]["state"] == "ready"
                            && w["status"]["divergence"]["state"] == "counted"
                    }));
            if ready {
                return view;
            }
        }
        assert!(
            start.elapsed() < DEADLINE,
            "the engine never published the repo with {worktrees} worktrees: {snap}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `registration.register` takes the caller's working folder.
fn register_codex(raw: &mut Raw, folder: &Path) {
    let _folder = CWD.lock().unwrap_or_else(|e| e.into_inner());
    let previous = std::env::current_dir().unwrap();
    std::env::set_current_dir(folder).unwrap();
    let answer = raw.call(
        methods::REGISTRATION_REGISTER,
        json!({"agent": {"kind": "other", "name": "Codex"}}),
    );
    std::env::set_current_dir(previous).unwrap();
    assert!(answer.get("error").is_none(), "registration: {answer}");
}

fn entry<'a>(result: &'a Value, name: &str) -> Option<&'a Value> {
    result["outcome"]["refs"]
        .as_array()?
        .iter()
        .find(|r| r["name"]["untrusted"] == name)
}

fn names(result: &Value) -> Vec<String> {
    result["outcome"]["refs"]
        .as_array()
        .unwrap_or_else(|| panic!("no refs in {result}"))
        .iter()
        .map(|r| r["name"]["untrusted"].as_str().unwrap().to_owned())
        .collect()
}

// ================================================================================== CKP007-001

#[test]
fn ckp007_001_methods_are_offered_to_tui_and_app_and_not_to_mcp() {
    let r = rich();
    let _d = Running::start(&r.e.tp);
    let cli = Client::connect(&r.e.tp.dirs(), ClientKind::Cli, PROTOCOL_VERSION).unwrap();
    let app = Client::connect(&r.e.tp.dirs(), ClientKind::Other, PROTOCOL_VERSION).unwrap();
    let mut mcp = Client::connect(&r.e.tp.dirs(), ClientKind::Mcp, PROTOCOL_VERSION).unwrap();
    for (name, params) in [
        (methods::REFS_LIST, refs_params(&r.e, None)),
        (methods::LOG_PAGE, log_params(&r.e, "refs/heads/main")),
    ] {
        assert!(
            !methods::spec(name).unwrap().mcp,
            "{name} is offered to MCP"
        );
        assert!(
            cli.hello().methods.iter().any(|m| m == name),
            "{name} not in the hello of the TUI"
        );
        assert!(
            app.hello().methods.iter().any(|m| m == name),
            "{name} not in the hello of the app"
        );
        assert!(
            !mcp.hello().methods.iter().any(|m| m == name),
            "{name} in the hello of mcp"
        );
        let err = mcp.call::<_, Value>(name, params).unwrap_err();
        match err {
            ClientError::Rpc(o) => assert_eq!(o.code, code::METHOD_NOT_FOUND, "{name}: {o:?}"),
            other => panic!("{name}: expected an RPC error, got {other}"),
        }
    }
}

#[test]
fn ckp007_001_an_extra_field_including_agent_and_path_is_invalid_params() {
    let r = rich();
    let _d = Running::start(&r.e.tp);
    let mut raw = Raw::cli(&r.e.tp);
    // Control: the plain requests are valid, so the rejections below are about the field.
    let control = raw.call(methods::REFS_LIST, refs_params(&r.e, None));
    assert!(
        control.get("error").is_none(),
        "the daemon does not serve refs.list: {control}"
    );
    let control = raw.call(methods::LOG_PAGE, log_params(&r.e, "refs/heads/main"));
    assert!(
        control.get("error").is_none(),
        "the daemon does not serve log.page: {control}"
    );
    for extra in ["agent", "path", "extra"] {
        for (method, params) in [
            (
                methods::LOG_PAGE,
                with(log_params(&r.e, "refs/heads/main"), extra, json!("x")),
            ),
            (
                methods::REFS_LIST,
                with(refs_params(&r.e, None), extra, json!("x")),
            ),
        ] {
            let answer = raw.call(method, params);
            assert_eq!(
                code_of(&answer),
                Some(code::INVALID_PARAMS),
                "{method} must reject the extra field `{extra}`: {answer}"
            );
        }
    }
}

// ================================================================================== CKP007-002

#[test]
fn ckp007_002_malformed_parameters_are_invalid_params() {
    let (_fx, e) = simple(|fx| import(fx, "mv", &numbered(5, "c")));
    let _d = Running::start(&e.tp);
    let mut raw = Raw::cli(&e.tp);
    let main = "refs/heads/main";
    // Control: a well-formed request passes the validation.
    let control = page(&mut raw, &log_params(&e, "refs/heads/mv"));
    assert_eq!(oids(&control).len(), 5);
    let mut cases: Vec<(String, Value)> = Vec::new();
    for bad in [
        "main",
        "HEAD",
        "HEAD~1",
        "main^",
        "@{-1}",
        ":/x",
        "refs/tags/v1",
        "refs/heads/a..b",
        "refs/heads/",
        "",
    ] {
        cases.push((format!("rev ref {bad:?}"), log_params(&e, bad)));
        cases.push((
            format!("base ref {bad:?}"),
            with(log_params(&e, main), "base", json!({"ref": bad})),
        ));
    }
    for bad in [
        "abc1234".to_owned(),
        "A".repeat(40),
        "a".repeat(39),
        "a".repeat(41),
        "HEAD~1".to_owned(),
        String::new(),
    ] {
        cases.push((
            format!("rev oid {bad:?}"),
            json!({"repo_id": e.repo_id, "rev": {"oid": bad}}),
        ));
    }
    cases.push((
        "rev ref over 1024 bytes".into(),
        log_params(&e, &format!("refs/heads/{}", "a".repeat(1_100))),
    ));
    for limit in [0, 201] {
        cases.push((
            format!("limit {limit}"),
            with(log_params(&e, main), "limit", json!(limit)),
        ));
    }
    let bad_filters = [
        String::new(),
        "a".repeat(257),
        "a\u{1}b".to_owned(),
        "a\u{7f}b".to_owned(),
        "a\u{85}b".to_owned(),
        "a\nb".to_owned(),
    ];
    for filter in &bad_filters {
        for field in ["text", "author"] {
            cases.push((
                format!("{field} {filter:?}"),
                with(log_params(&e, main), field, json!(filter)),
            ));
        }
        cases.push((
            format!("name_contains {filter:?}"),
            refs_params(&e, Some(filter)),
        ));
    }
    for cursor in [
        "a".repeat(31),
        "a".repeat(33),
        "A".repeat(32),
        "g".repeat(32),
        String::new(),
    ] {
        cases.push((
            format!("cursor {cursor:?}"),
            with(log_params(&e, main), "cursor", json!(cursor)),
        ));
    }
    for (label, params) in cases {
        let method = if params.get("rev").is_some() {
            methods::LOG_PAGE
        } else {
            methods::REFS_LIST
        };
        let answer = raw.call(method, params);
        assert_eq!(
            code_of(&answer),
            Some(code::INVALID_PARAMS),
            "{method} with {label} must be invalid-params: {answer}"
        );
    }
}

#[test]
fn ckp007_002_a_cursor_with_another_rev_or_text_is_invalid_params() {
    let (_fx, e) = simple(|fx| {
        import(fx, "mv", &numbered(30, "c"));
        import(fx, "other", &numbered(30, "c"));
    });
    let _d = Running::start(&e.tp);
    let mut raw = Raw::cli(&e.tp);
    let base = with(log_params(&e, "refs/heads/mv"), "limit", json!(5));
    let first = page(&mut raw, &base);
    let cursor = first["next_cursor"].as_str().expect("a cursor").to_owned();
    let with_cursor = |p: Value| with(p, "cursor", json!(cursor));
    // Control: the same parameters with the cursor are the next page.
    let next = page(&mut raw, &with_cursor(base.clone()));
    assert_ne!(oids(&next), oids(&first));
    for (label, params) in [
        (
            "another rev",
            with_cursor(with(
                base.clone(),
                "rev",
                json!({"ref": "refs/heads/other"}),
            )),
        ),
        (
            "another text",
            with_cursor(with(base.clone(), "text", json!("c"))),
        ),
        (
            "another author",
            with_cursor(with(base.clone(), "author", json!("a"))),
        ),
        (
            "another base",
            with_cursor(with(
                base.clone(),
                "base",
                json!({"ref": "refs/heads/other"}),
            )),
        ),
    ] {
        let answer = raw.call(methods::LOG_PAGE, params);
        assert_eq!(
            code_of(&answer),
            Some(code::INVALID_PARAMS),
            "a cursor with {label} must be invalid-params: {answer}"
        );
    }
    // The limit may change between pages.
    let resized = page(&mut raw, &with_cursor(with(base, "limit", json!(7))));
    assert_eq!(oids(&resized).len(), 7);
}

// ================================================================================== CKP007-003

#[test]
fn ckp007_003_lists_every_branch_with_worktree_agent_and_tracking() {
    let r = rich();
    let _d = Running::start(&r.e.tp);
    let mut raw = Raw::cli(&r.e.tp);
    wait_repo(&mut raw, &r.e, 3, false);
    register_codex(&mut raw, &r.feat);
    let result = ask_until(
        &mut raw,
        methods::REFS_LIST,
        &refs_params(&r.e, None),
        |res| entry(res, "refs/heads/feat").is_some_and(|f| f.get("agent").is_some()),
    );
    assert_eq!(
        names(&result),
        [
            "refs/heads/feat",
            "refs/heads/feat-pagos",
            "refs/heads/feat-pagos-v2",
            "refs/heads/loose",
            "refs/heads/main",
            "refs/heads/solo",
            "refs/heads/work",
            "refs/remotes/origin/feat",
        ],
        "every branch, locals before remotes, each by name"
    );
    assert_eq!(result["outcome"]["total"], 8);
    assert_eq!(result["outcome"]["has_more"], false);
    let feat = entry(&result, "refs/heads/feat").unwrap();
    assert_eq!(feat["kind"], "local");
    assert_eq!(feat["tip"], rev_of(&r.fx, "refs/heads/feat"), "{feat}");
    assert_eq!(
        feat["worktree"]["untrusted"],
        r.feat.to_str().unwrap(),
        "feat is checked out in its worktree"
    );
    assert!(
        feat.get("agent").is_some(),
        "the session of the worktree is its agent"
    );
    assert_eq!(
        feat["tracking"]["upstream"]["untrusted"], "origin/feat",
        "{feat}"
    );
    assert_eq!(
        feat["tracking"]["counts"],
        json!({"state": "counted",
               "ahead": {"count": 2, "exact": true},
               "behind": {"count": 1, "exact": true}}),
        "feat is 2 ahead of and 1 behind its upstream"
    );
    let solo = entry(&result, "refs/heads/solo").unwrap();
    assert_eq!(solo["worktree"]["untrusted"], r.solo.to_str().unwrap());
    assert!(
        solo.get("agent").is_none(),
        "a worktree without session has no agent"
    );
    let loose = entry(&result, "refs/heads/loose").unwrap();
    assert!(loose.get("worktree").is_none() && loose.get("agent").is_none());
    let remote = entry(&result, "refs/remotes/origin/feat").unwrap();
    assert_eq!(remote["kind"], "remote");
    assert!(remote.get("tracking").is_none() && remote.get("worktree").is_none());
}

#[test]
fn ckp007_003_the_name_filter_ignores_case() {
    let r = rich();
    let _d = Running::start(&r.e.tp);
    let mut raw = Raw::cli(&r.e.tp);
    for filter in ["pagos", "PAGOS"] {
        let result = ask_until(
            &mut raw,
            methods::REFS_LIST,
            &refs_params(&r.e, Some(filter)),
            |_| true,
        );
        assert_eq!(
            names(&result),
            ["refs/heads/feat-pagos", "refs/heads/feat-pagos-v2"],
            "the filter {filter:?} must bring feat-pagos and feat-pagos-v2"
        );
        assert_eq!(result["outcome"]["total"], 2);
    }
}

#[test]
fn ckp007_003_501_branches_give_500_with_the_real_total_and_cut_count() {
    let (fx, e) = simple(|fx| {
        let head = rev_of(fx, "HEAD");
        let mut input = String::new();
        for i in 0..500 {
            input.push_str(&format!("create refs/heads/b{i:03} {head}\n"));
        }
        let mut child = fx
            .git_command(&fx.repo, &["update-ref", "--stdin"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success(), "update-ref failed");
    });
    let _ = &fx;
    let _d = Running::start(&e.tp);
    let mut raw = Raw::cli(&e.tp);
    let result = ask_until(&mut raw, methods::REFS_LIST, &refs_params(&e, None), |_| {
        true
    });
    let outcome = &result["outcome"];
    assert_eq!(outcome["refs"].as_array().unwrap().len(), 500);
    assert_eq!(outcome["total"], 501, "500 branches plus main");
    assert_eq!(outcome["has_more"], true);
    assert_eq!(outcome["cut"], "count");
}

#[test]
fn ckp007_003_with_the_deadline_past_the_count_is_not_counted() {
    let r = rich();
    let _d = Running::start_with(&r.e.tp, Some(Duration::from_millis(1)));
    let mut raw = Raw::cli(&r.e.tp);
    let result = ask_until(
        &mut raw,
        methods::REFS_LIST,
        &refs_params(&r.e, None),
        |_| true,
    );
    assert_eq!(
        result["outcome"]["total"], 8,
        "every branch still arrives: {result}"
    );
    let feat = entry(&result, "refs/heads/feat").unwrap();
    assert_eq!(
        feat["tracking"]["counts"]["state"], "not-counted",
        "with the deadline past the count is not done: {feat}"
    );
}

// ================================================================================== CKP007-004

#[test]
fn ckp007_004_pages_of_50_give_every_commit_once_newest_first() {
    let (_fx, e) = simple(|fx| import(fx, "long", &numbered(1_000, "commit")));
    let _d = Running::start(&e.tp);
    let mut raw = Raw::cli(&e.tp);
    let params = with(log_params(&e, "refs/heads/long"), "limit", json!(50));
    let pages = walk(&mut raw, &params);
    assert_eq!(pages.len(), 20);
    let mut all: Vec<Value> = Vec::new();
    for (i, p) in pages.iter().enumerate() {
        assert_eq!(oids(p).len(), 50, "page {i}");
        assert_eq!(p["examined_total"], 50 * (i as u64 + 1));
        all.extend(p["commits"].as_array().unwrap().iter().cloned());
    }
    let ids: HashSet<&str> = all.iter().map(|c| c["oid"].as_str().unwrap()).collect();
    assert_eq!(ids.len(), 1_000, "every commit exactly once");
    let dates: Vec<i64> = all
        .iter()
        .map(|c| c["committed_utc_ms"].as_i64().unwrap())
        .collect();
    assert!(
        dates.windows(2).all(|w| w[0] >= w[1]),
        "the commit time must not grow along the walk"
    );
    let last = pages.last().unwrap();
    assert_eq!(last["has_more"], false);
    assert!(last.get("next_cursor").is_none());
}

#[test]
fn ckp007_004_repeating_a_page_with_the_same_cursor_gives_the_same_page() {
    let (_fx, e) = simple(|fx| import(fx, "long", &numbered(120, "commit")));
    let _d = Running::start(&e.tp);
    let mut raw = Raw::cli(&e.tp);
    let params = with(log_params(&e, "refs/heads/long"), "limit", json!(50));
    let first = page(&mut raw, &params);
    let with_cursor = with(params, "cursor", first["next_cursor"].clone());
    let a = page(&mut raw, &with_cursor);
    let b = page(&mut raw, &with_cursor);
    assert_eq!(a["commits"], b["commits"], "the same cursor, the same page");
    assert_ne!(a["commits"], first["commits"]);
}

// ================================================================================== CKP007-005

#[test]
fn ckp007_005_moving_the_tip_or_the_base_between_pages_is_tip_moved() {
    let (fx, e) = simple(|fx| {
        import(fx, "mv", &numbered(120, "c"));
        import(fx, "basey", &numbered(5, "b"));
    });
    let _d = Running::start(&e.tp);
    let mut raw = Raw::cli(&e.tp);
    // The tip of the branch moves.
    let params = with(log_params(&e, "refs/heads/mv"), "limit", json!(50));
    let first = page(&mut raw, &params);
    let next = with(params.clone(), "cursor", first["next_cursor"].clone());
    let before = rev_of(&fx, "refs/heads/mv");
    fx.git(&["update-ref", "refs/heads/mv", "refs/heads/mv~1"]);
    assert_eq!(
        restart_reason(&mut raw, &next),
        "tip-moved",
        "the branch moved between pages"
    );
    // A restart is answered from the first page again.
    fx.git(&["update-ref", "refs/heads/mv", &before]);
    assert_eq!(page(&mut raw, &params)["commits"], first["commits"]);
    // The base moves.
    let ranged = with(params, "base", json!({"ref": "refs/heads/basey"}));
    let first = page(&mut raw, &ranged);
    let next = with(ranged, "cursor", first["next_cursor"].clone());
    fx.git(&["update-ref", "refs/heads/basey", "refs/heads/basey~1"]);
    assert_eq!(
        restart_reason(&mut raw, &next),
        "tip-moved",
        "the base moved between pages"
    );
}

#[test]
fn ckp007_005_a_foreign_a_tampered_and_a_discarded_cursor_are_expired() {
    let (_fx, e) = simple(|fx| import(fx, "mv", &numbered(30, "c")));
    let _d = Running::start(&e.tp);
    let mut raw = Raw::cli(&e.tp);
    let mut other = Raw::cli(&e.tp);
    let params = with(log_params(&e, "refs/heads/mv"), "limit", json!(1));
    let cursors: Vec<String> = (0..9)
        .map(|_| {
            page(&mut raw, &params)["next_cursor"]
                .as_str()
                .expect("a cursor")
                .to_owned()
        })
        .collect();
    let using = |c: &str| with(params.clone(), "cursor", json!(c));
    // Control: the newest cursor of the connection is valid.
    assert_eq!(page(&mut raw, &using(&cursors[8]))["examined_total"], 2);
    // The cursor of another connection.
    assert_eq!(restart_reason(&mut other, &using(&cursors[8])), "expired");
    // A cursor with one character changed.
    let mut tampered = cursors[8].clone();
    let last = if tampered.ends_with('0') { "1" } else { "0" };
    tampered.replace_range(31.., last);
    assert_eq!(restart_reason(&mut raw, &using(&tampered)), "expired");
    // The first of 9 cursors was dropped (the table keeps 8).
    assert_eq!(restart_reason(&mut raw, &using(&cursors[0])), "expired");
}

// ================================================================================== CKP007-006

#[test]
fn ckp007_006_a_range_has_as_many_commits_as_the_ahead_and_the_lane_total() {
    let r = rich();
    let _d = Running::start(&r.e.tp);
    let mut raw = Raw::cli(&r.e.tp);
    let view = wait_repo(&mut raw, &r.e, 3, true);
    let ahead = view["worktrees"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| Path::new(w["path"]["untrusted"].as_str().unwrap()) == r.feat.as_path())
        .map(|w| {
            w["status"]["divergence"]["ahead"]["count"]
                .as_u64()
                .unwrap()
        })
        .unwrap();
    let lanes = raw.call(methods::GRAPH_LANES, json!({"repo_id": r.e.repo_id}));
    let total = lanes["result"]["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| Path::new(l["worktree"]["untrusted"].as_str().unwrap()) == r.feat.as_path())
        .map(|l| l["state"]["ready"]["total"]["count"].as_u64().unwrap())
        .unwrap();
    let ranged = with(
        log_params(&r.e, "refs/heads/feat"),
        "base",
        json!({"ref": "refs/heads/main"}),
    );
    let pages = walk(&mut raw, &ranged);
    let got: usize = pages.iter().map(|p| oids(p).len()).sum();
    assert_eq!(got, 2, "base..feat holds the 2 commits of feat");
    assert_eq!(got as u64, ahead, "as many as the ahead of the worktree");
    assert_eq!(got as u64, total, "as many as the total of its lane");
}

#[test]
fn ckp007_006_everything_unreachable_answers_the_same_not_found() {
    let r = rich();
    let fx = &r.fx;
    let reachable = rev_of(fx, "refs/heads/main");
    std::fs::write(fx.repo.join("loose.txt"), "loose\n").unwrap();
    let blob = fx
        .git(&["hash-object", "-w", "loose.txt"])
        .trim()
        .to_owned();
    let tree = rev_of(fx, "main^{tree}");
    let orphan = fx
        .git(&["commit-tree", &tree, "-m", "orphan"])
        .trim()
        .to_owned();
    fx.git_in(
        &fx.other_repo,
        &["commit", "-q", "--allow-empty", "-m", "elsewhere"],
    );
    let foreign = rev_of_in(fx, &fx.other_repo, "HEAD");
    let ghost = "1".repeat(40);
    let _d = Running::start(&r.e.tp);
    let mut raw = Raw::cli(&r.e.tp);
    wait_repo(&mut raw, &r.e, 3, false);
    let by_oid = |oid: &str| json!({"repo_id": r.e.repo_id, "rev": {"oid": oid}});
    // Control: a reachable oid is served.
    let served = page(&mut raw, &by_oid(&reachable));
    assert!(!oids(&served).is_empty());
    let baseline = raw.call(methods::LOG_PAGE, by_oid(&ghost));
    assert_eq!(code_of(&baseline), Some(code::NOT_FOUND), "{baseline}");
    for (name, oid) in [
        ("loose blob", &blob),
        ("orphan commit", &orphan),
        ("commit of another repo", &foreign),
    ] {
        let a = raw.call(methods::LOG_PAGE, by_oid(oid));
        assert_eq!(
            a["error"], baseline["error"],
            "{name} must answer the same not-found as a nonexistent oid"
        );
        let as_base = with(
            log_params(&r.e, "refs/heads/main"),
            "base",
            json!({"oid": oid}),
        );
        let a = raw.call(methods::LOG_PAGE, as_base);
        assert_eq!(
            a["error"], baseline["error"],
            "{name} as base must answer the same not-found"
        );
    }
    // A ref that does not exist is a not-found too.
    let missing = raw.call(methods::LOG_PAGE, log_params(&r.e, "refs/heads/nope"));
    assert_eq!(code_of(&missing), Some(code::NOT_FOUND), "{missing}");
}

fn rev_of_in(fx: &Fixture, dir: &Path, spec: &str) -> String {
    fx.git_in(dir, &["rev-parse", spec]).trim().to_owned()
}

// ================================================================================== CKP007-007

#[test]
fn ckp007_007_text_and_author_filters_find_the_commit_with_no_actor_and_no_email() {
    let r = rich();
    let _d = Running::start(&r.e.tp);
    let mut raw = Raw::cli(&r.e.tp);
    let work = log_params(&r.e, "refs/heads/work");
    let mut answers: Vec<Value> = Vec::new();
    let mut ask = |raw: &mut Raw, extra: Vec<(&str, Value)>| -> Value {
        let mut p = work.clone();
        for (k, v) in extra {
            p = with(p, k, v);
        }
        let outcome = page(raw, &p);
        answers.push(outcome.clone());
        outcome
    };
    let by_text = ask(&mut raw, vec![("text", json!("rounding"))]);
    assert_eq!(oids(&by_text).len(), 1, "{by_text}");
    let found = &by_text["commits"][0];
    assert_eq!(found["summary"]["untrusted"], SUBJECT);
    assert_eq!(found["author"]["untrusted"], AUTHOR);
    let mut keys: Vec<&str> = found
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "author",
            "committed_utc_ms",
            "oid",
            "parents",
            "parents_total",
            "summary"
        ],
        "a commit carries no actor, no email, no body"
    );
    let by_author = ask(&mut raw, vec![("author", json!("CLAUDE-1"))]);
    assert_eq!(oids(&by_author), oids(&by_text), "the author ignores case");
    let literal = ask(&mut raw, vec![("text", json!(".*[("))]);
    assert_eq!(
        literal["commits"][0]["summary"]["untrusted"], "chore: odd .*[( chars",
        "pattern characters are searched literally"
    );
    assert_eq!(oids(&literal).len(), 1);
    let both = ask(
        &mut raw,
        vec![("text", json!("rounding")), ("author", json!("claude"))],
    );
    assert_eq!(oids(&both), oids(&by_text));
    let none = ask(
        &mut raw,
        vec![("text", json!("rounding")), ("author", json!("ana"))],
    );
    assert!(
        oids(&none).is_empty(),
        "text and author must both hold: {none}"
    );
    for a in &answers {
        assert!(
            !a.to_string().contains("canary.invalid"),
            "an email reached the answer: {a}"
        );
    }
}

// ================================================================================== CKP007-008

#[test]
fn ckp007_008_a_search_without_results_cuts_at_10000_and_follows_to_25000() {
    let (_fx, e) = simple(|fx| import(fx, "huge", &numbered(25_000, "commit")));
    let _d = Running::start_with(&e.tp, Some(Duration::from_secs(120)));
    let mut raw = Raw::cli(&e.tp);
    let params = with(
        log_params(&e, "refs/heads/huge"),
        "text",
        json!("kubernetes"),
    );
    let pages = walk(&mut raw, &params);
    let first = &pages[0];
    assert_eq!(oids(first).len(), 0, "nothing matches");
    assert_eq!(first["examined"], 10_000);
    assert_eq!(first["cut"], "examined");
    assert_eq!(first["has_more"], true);
    assert!(first["next_cursor"].is_string());
    let last = pages.last().unwrap();
    assert_eq!(last["has_more"], false);
    assert_eq!(
        last["examined_total"], 25_000,
        "following the cursors the search covers the whole branch"
    );
}

#[test]
fn ckp007_008_a_forced_deadline_cuts_by_time_with_a_cursor() {
    let (_fx, e) = simple(|fx| import(fx, "huge", &numbered(25_000, "commit")));
    let _d = Running::start_with(&e.tp, Some(Duration::from_millis(1)));
    let mut raw = Raw::cli(&e.tp);
    let params = with(
        log_params(&e, "refs/heads/huge"),
        "text",
        json!("kubernetes"),
    );
    let first = page(&mut raw, &params);
    assert_eq!(first["cut"], "time", "{first}");
    assert_eq!(first["has_more"], true);
    assert!(
        first["next_cursor"].is_string(),
        "a cut by time keeps a cursor"
    );
}

#[test]
fn ckp007_008_long_subjects_respect_the_byte_cap_and_a_filtered_follow_loses_nothing() {
    // 400 commits, every other one a match with a 256-byte subject of control characters.
    let commits: Vec<C> = (0..400)
        .map(|i| {
            if i % 2 == 0 {
                c(
                    &format!("needle {i:03}{}", "\u{1}".repeat(240)),
                    &"x".repeat(250),
                )
            } else {
                c(&format!("other {i:03}"), "A")
            }
        })
        .collect();
    let (_fx, e) = simple(|fx| import(fx, "fat", &commits));
    let _d = Running::start(&e.tp);
    let mut raw = Raw::cli(&e.tp);
    let params = with(
        with(log_params(&e, "refs/heads/fat"), "text", json!("needle")),
        "limit",
        json!(200),
    );
    let pages = walk(&mut raw, &params);
    let mut seen: Vec<String> = Vec::new();
    for p in &pages {
        assert!(
            p.to_string().len() <= 768 * 1024,
            "a page is {} bytes, over 768 KiB",
            p.to_string().len()
        );
        if p["cut"] == "bytes" {
            assert_eq!(p["has_more"], true, "a cut by bytes leaves commits: {p}");
        }
        seen.extend(oids(p));
    }
    assert_eq!(
        seen.iter().collect::<HashSet<_>>().len(),
        seen.len(),
        "following the cursors repeats no commit"
    );
    assert_eq!(
        seen.len(),
        200,
        "following the cursors loses no matching commit"
    );
}

// ================================================================================== CKP007-009

#[test]
fn ckp007_009_cancel_of_a_log_page_in_flight_gets_query_cancelled() {
    let (_fx, e) = simple(|fx| import(fx, "mv", &numbered(30, "c")));
    let gate = QueryGate::closed();
    let _d = Running::start_with_gate(&e.tp, None, Some(gate.clone()));
    let mut raw = Raw::cli(&e.tp);
    let id = raw.next_id;
    let ids = raw.write(&[
        (methods::LOG_PAGE, log_params(&e, "refs/heads/mv")),
        (methods::QUERY_CANCEL, json!({"request": id})),
    ]);
    let cancel = raw.answer(ids[1]);
    assert_eq!(cancel["result"], json!({"cancelled": true}), "{cancel}");
    gate.open();
    let page = raw.answer(ids[0]);
    assert_eq!(
        code_of(&page),
        Some(QUERY_CANCELLED),
        "the cancelled log.page answers query-cancelled: {page}"
    );
}

#[test]
fn ckp007_009_second_query_is_busy_at_once() {
    let (_fx, e) = simple(|fx| import(fx, "mv", &numbered(30, "c")));
    let gate = QueryGate::closed();
    let _d = Running::start_with_gate(&e.tp, None, Some(gate.clone()));
    let mut raw = Raw::cli(&e.tp);
    let ids = raw.write(&[
        (methods::LOG_PAGE, log_params(&e, "refs/heads/mv")),
        (methods::REFS_LIST, refs_params(&e, None)),
    ]);
    // The first one is held in the pool, so the second is refused while the gate is closed.
    let second = raw.answer(ids[1]);
    assert_eq!(
        code_of(&second),
        Some(QUERY_BUSY),
        "a second query on the connection gets query-busy at once: {second}"
    );
    assert_eq!(second["error"]["data"]["limit"], 1, "{second}");
    gate.open();
    let first = raw.answer(ids[0]);
    assert!(
        first.get("error").is_none(),
        "the first query is not harmed: {first}"
    );
}

// ================================================================================== CKP007-010

#[test]
fn ckp007_010_malformed_unknown_and_unobserved_repos() {
    let r = rich();
    let _d = Running::start(&r.e.tp);
    let mut raw = Raw::cli(&r.e.tp);
    wait_repo(&mut raw, &r.e, 3, false);
    for (method, params) in [
        (
            methods::LOG_PAGE,
            json!({"repo_id": "../not a repo id", "rev": {"ref": "refs/heads/main"}}),
        ),
        (methods::REFS_LIST, json!({"repo_id": "../not a repo id"})),
    ] {
        let a = raw.call(method, params);
        assert_eq!(code_of(&a), Some(code::INVALID_PARAMS), "{method}: {a}");
    }
    for (method, params) in [
        (
            methods::LOG_PAGE,
            json!({"repo_id": "ffffffff", "rev": {"ref": "refs/heads/main"}}),
        ),
        (methods::REFS_LIST, json!({"repo_id": "ffffffff"})),
    ] {
        let a = raw.call(method, params);
        assert_eq!(
            code_of(&a),
            Some(code::NOT_FOUND),
            "{method}: an unknown repo with the engine observing is not-found: {a}"
        );
    }
}

#[test]
fn ckp007_010_a_repo_not_observed_answers_repo_unavailable_in_both_methods() {
    let (fx, e) = simple(|_| {});
    // Known to the profile but its Git directory cannot be opened.
    std::fs::remove_dir_all(fx.repo.join(".git")).unwrap();
    let _d = Running::start(&e.tp);
    let mut raw = Raw::cli(&e.tp);
    let start = Instant::now();
    loop {
        let snap = raw.call(methods::ENGINE_SNAPSHOT, json!({}));
        let unavailable = snap["result"]["repos"].as_array().is_some_and(|r| {
            r.iter()
                .any(|r| r["repo_id"] == e.repo_id.as_str() && r["state"] == "unavailable")
        });
        if unavailable {
            break;
        }
        assert!(
            start.elapsed() < DEADLINE,
            "the engine never published the repo as unavailable: {snap}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    for (method, params) in [
        (methods::REFS_LIST, refs_params(&e, None)),
        (methods::LOG_PAGE, log_params(&e, "refs/heads/main")),
    ] {
        let a = raw.call(method, params);
        assert!(
            a.get("error").is_none(),
            "{method}: a known repo that is not observed is a result, never an error: {a}"
        );
        assert_eq!(
            a["result"]["outcome"],
            json!({"state": "repo-unavailable"}),
            "{method}: {a}"
        );
    }
}

// ================================================================================== CKP007-011

#[test]
fn ckp007_011_no_exec_refs_and_log_never_run_a_program_of_the_repo() {
    let fx = Fixture::busy(&git());
    populate(&fx);
    let canary = Canary::arm(fx);
    let e = env_with(&canary.f);
    let _d = Running::start(&e.tp);
    let mut raw = Raw::cli(&e.tp);
    let refs = ask_until(
        &mut raw,
        methods::REFS_LIST,
        &refs_params(&e, Some("feat")),
        |_| true,
    );
    assert!(
        !names(&refs).is_empty(),
        "refs.list answered nothing: the check would be vacuous"
    );
    let log = page(
        &mut raw,
        &with(
            with(log_params(&e, "refs/heads/work"), "text", json!("rounding")),
            "author",
            json!("claude"),
        ),
    );
    assert_eq!(oids(&log).len(), 1, "log.page found nothing: {log}");
    let _ = page(&mut raw, &log_params(&e, "refs/heads/main"));
    assert!(
        canary.fired().is_empty(),
        "a query ran a program of the repo: {:?}",
        canary.fired()
    );
}

// ================================================================================== CKP007-012

fn queries(raw: &mut Raw, e: &Env) {
    let _ = ask_until(
        raw,
        methods::REFS_LIST,
        &refs_params(e, Some("feat")),
        |_| true,
    );
    let by_text = with(log_params(e, "refs/heads/work"), "text", json!("rounding"));
    let _ = page(raw, &by_text);
    let by_author = with(log_params(e, "refs/heads/work"), "author", json!("claude"));
    let _ = page(raw, &by_author);
    let first = page(
        raw,
        &with(log_params(e, "refs/heads/work"), "limit", json!(1)),
    );
    let next = with(
        with(log_params(e, "refs/heads/work"), "limit", json!(1)),
        "cursor",
        first["next_cursor"].clone(),
    );
    let _ = page(raw, &next);
}

#[test]
fn ckp007_012_the_secrets_reach_only_who_asked_and_nothing_is_persisted() {
    let r = rich();
    let d = Running::start(&r.e.tp);
    let mut watcher = Raw::cli(&r.e.tp);
    subscribe_global(&mut watcher);
    let mut raw = Raw::cli(&r.e.tp);
    queries(&mut raw, &r.e);
    let marker = d.marker();
    until_event(&mut watcher, marker);
    let secrets = [SUBJECT, AUTHOR, EMAIL, "Ana Pérez"];
    for line in &watcher.log {
        for s in secrets {
            assert!(
                !line.contains(s),
                "a query answer reached another connection or the stream ({s}): {line}"
            );
        }
    }
    drop(d);
    let mut checked = 0;
    for file in common::files_under(r.e.tp.root.path()) {
        let text = String::from_utf8_lossy(&std::fs::read(&file).unwrap_or_default()).into_owned();
        checked += 1;
        for s in secrets {
            assert!(!text.contains(s), "`{s}` persisted in {}", file.display());
        }
    }
    assert!(checked > 0);
}

#[test]
fn ckp007_012_log_lines_carry_only_their_fields() {
    let r = rich();
    let d = Running::start(&r.e.tp);
    let mut raw = Raw::cli(&r.e.tp);
    queries(&mut raw, &r.e);
    drop(d);
    let mut lines: Vec<String> = Vec::new();
    for file in common::files_under(r.e.tp.root.path()) {
        let text = String::from_utf8_lossy(&std::fs::read(&file).unwrap_or_default()).into_owned();
        lines.extend(text.lines().map(str::to_owned));
    }
    let expected: [(&str, &[&str]); 2] = [
        ("refs_list", &["repo", "ms", "refs", "cut"]),
        (
            "log_page",
            &["repo", "ms", "commits", "examined", "cut", "resumed"],
        ),
    ];
    let tips = [
        rev_of(&r.fx, "refs/heads/work"),
        rev_of(&r.fx, "refs/heads/feat"),
    ];
    for (event, fields) in expected {
        let mine: Vec<&String> = lines
            .iter()
            .filter(|l| l.split_whitespace().nth(2) == Some(event))
            .collect();
        assert!(!mine.is_empty(), "no `{event}` log line was written");
        let want: HashSet<&str> = fields.iter().copied().collect();
        for line in mine {
            let keys: HashSet<&str> = line
                .split_whitespace()
                .skip(3)
                .map(|t| t.split('=').next().unwrap())
                .collect();
            assert_eq!(keys, want, "`{event}` carries other fields: {line}");
            for leaked in [
                SUBJECT,
                AUTHOR,
                EMAIL,
                "refs/heads",
                "feat",
                "rounding",
                tips[0].as_str(),
                tips[1].as_str(),
            ] {
                assert!(!line.contains(leaked), "`{event}` leaks {leaked}: {line}");
            }
        }
    }
}
