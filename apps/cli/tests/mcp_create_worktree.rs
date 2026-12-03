//! US-MCP-019 end to end: an agent creates a branch and its worktree through `raptor-mcp`'s
//! `create_worktree` tool, gets the refusals of the story (invalid branch, a branch or folder
//! that exists, a symlinked parent, no confirmed base) without effects, and an agent that talks
//! to the engine without the MCP gets `not-available-for-layer`. The real `raptor` and
//! `raptor-mcp` binaries over a temporary machine: temporary repo and profile, never this repo
//! nor the real profile (NFR-01).
//!
//! The harness is the one of `mcp_snapshot.rs` (a simulated agent that is a copy of this test
//! binary named `raptor-fake-agent`, reserved commands under a pty), copied and not shared.
//! Guardrails is installed with the reserved command, which confirms the base. No fixed waits:
//! every read of a server answer has a deadline.
//!
//! macOS only, like `mcp_snapshot.rs`. Linux and Windows: Pendiente: etapa de validación
//! multiplataforma (DEP-MCP-9).
#![cfg(target_os = "macos")]

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use gitraptor_api::PROTOCOL_VERSION;
use gitraptor_api::messages::ClientKind;
use gitraptor_api::methods;
use gitraptor_core::client::{Client, ClientError};
use gitraptor_core::daemon::running_pid;
use gitraptor_core::profile::ProfileDirs;
use gitraptor_testkit::Fixture;
use gitraptor_testkit::fixture::git_from_path;
use serde_json::{Value, json};

const RAPTOR: &str = env!("CARGO_BIN_EXE_raptor");
const FAKE_AGENT: &str = "raptor-fake-agent";
const FAKE_AGENT_ARGV: &str = "RAPTOR_FAKE_AGENT_ARGV";
const DIRECT_ARGS: &str = "RAPTOR_DIRECT_ARGS";
const DIRECT_WORKTREE: &str = "RAPTOR_DIRECT_WORKTREE";
const DEADLINE: Duration = Duration::from_secs(60);
const NEXT: &str = "This session stays in its worktree; to work in the new one, open an agent session in that folder.";

/// Entry point of the simulated agent: when this test binary runs as `raptor-fake-agent` with
/// `RAPTOR_FAKE_AGENT_ARGV`, it runs that command as its child (sharing its pipes) and exits
/// with its status. As a normal test it does nothing.
#[test]
fn fake_agent_entry() {
    let Some(argv) = std::env::var_os(FAKE_AGENT_ARGV) else {
        return;
    };
    let argv: Vec<String> = serde_json::from_str(argv.to_str().unwrap()).unwrap();
    let status = Command::new(&argv[0])
        .args(&argv[1..])
        .env_remove(FAKE_AGENT_ARGV)
        .status()
        .unwrap();
    std::process::exit(status.code().unwrap_or(1));
}

/// Entry point of a direct JSON-RPC client (no `raptor-mcp`): with `RAPTOR_DIRECT_ARGS`, a JSON
/// list of argument objects, it connects as a client of kind `other` from its working folder and
/// prepares a `create-worktree` plan with each, printing how far each got as one JSON line. As a
/// normal test it does nothing.
#[test]
fn direct_create_worktree_entry() {
    let Some(list) = std::env::var_os(DIRECT_ARGS) else {
        return;
    };
    let list: Vec<Value> = serde_json::from_str(list.to_str().unwrap()).unwrap();
    let dirs = ProfileDirs::resolve().unwrap();
    let mut client = Client::connect(&dirs, ClientKind::Other, PROTOCOL_VERSION).unwrap();
    let worktree = std::env::var(DIRECT_WORKTREE).unwrap();
    let mcp_profile = client.hello().profile == gitraptor_api::messages::ConnectionProfile::Mcp;
    println!();
    for args in list {
        let mut params = json!({"operation": "create-worktree", "args": args, "surface": "cli"});
        if mcp_profile {
            // The `mcp` profile takes the worktree from the caller's working folder.
            std::env::set_current_dir(&worktree).unwrap();
        } else {
            params["worktree"] = json!(worktree);
        }
        let answer = match client.call::<_, Value>(methods::OPERATION_PREPARE, params) {
            Ok(done) => json!({"stage": "prepare", "ok": done}),
            Err(ClientError::Rpc(e)) => json!({"stage": "prepare", "code": e.code, "data": e.data,
                "profile": if mcp_profile { "mcp" } else { "full" }}),
            Err(other) => json!({"stage": "prepare", "other": other.to_string()}),
        };
        println!("{answer}");
    }
}

/// `raptor-mcp` next to `raptor`; built there if this package was tested alone.
fn server() -> PathBuf {
    gitraptor_testkit::sibling_bin(Path::new(RAPTOR), "gitraptor-mcp", "raptor-mcp")
}

/// The repo and its linked worktree `shop-feat-a` (the agent's session), observed and enabled for
/// the MCP. `linked`: the repo lives at `<root>/link/shop` with `link` a symlink to `<root>/work`.
struct Machine {
    f: Fixture,
    repo: PathBuf,
    wt: PathBuf,
}

impl Machine {
    fn new() -> Self {
        Self::build(false, true)
    }

    fn without_base() -> Self {
        Self::build(false, false)
    }

    fn linked() -> Self {
        Self::build(true, true)
    }

    /// A plain repo whose personal `cockpit.worktreePathTemplate` puts new worktrees under
    /// `<root>/link`, a symlink to `<root>/work`: the parent of the new path crosses a link.
    fn symlinked_template() -> Self {
        Self::build_with(false, true, true)
    }

    fn build(linked: bool, guard: bool) -> Self {
        Self::build_with(linked, guard, false)
    }

    fn build_with(linked: bool, guard: bool, symlinked_template: bool) -> Self {
        let f = Fixture::with_commit(&git_from_path());
        // The parent of the repos must be private to its owner and not writable by others.
        std::fs::set_permissions(&f.root, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (repo, wt) = if linked {
            let work = f.root.join("work");
            std::fs::create_dir(&work).unwrap();
            std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::rename(&f.repo, work.join("shop")).unwrap();
            std::os::unix::fs::symlink(&work, f.root.join("link")).unwrap();
            let repo = f.root.join("link").join("shop");
            f.git_in(&repo, &["branch", "feat-a"]);
            let wt = f.root.join("link").join("shop-feat-a");
            f.git_in(&repo, &["worktree", "add", "-q", path(&wt), "feat-a"]);
            (repo, wt)
        } else {
            f.git(&["branch", "feat-a"]);
            let wt = f.add_worktree("shop-feat-a", "feat-a");
            (f.repo.clone(), wt)
        };
        for dir in ["", "data", "config", "state"] {
            std::fs::set_permissions(f.profile.join(dir), std::fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        if symlinked_template {
            let work = f.root.join("work");
            std::fs::create_dir(&work).unwrap();
            std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::os::unix::fs::symlink(&work, f.root.join("link")).unwrap();
            let template = format!("{}/link/<repo>-<rama>", path(&f.root));
            let config = ProfileDirs::under_root(&f.profile).config;
            std::fs::write(
                config.join("settings.json"),
                json!({"cockpit": {"worktreePathTemplate": template}}).to_string(),
            )
            .unwrap();
        }
        let m = Self { f, repo, wt };
        let shown = path(&m.repo).to_owned();
        m.ok(&["repo", "add", &shown]);
        m.ok(&["mcp", "enable", &shown]);
        if guard {
            m.ok(&["guard", "install", "--yes", &shown]);
        }
        m
    }

    fn env(&self) -> Vec<(&'static str, OsString)> {
        vec![
            (
                "GITRAPTOR_PROFILE_DIR",
                self.f.profile.clone().into_os_string(),
            ),
            ("GITRAPTOR_AGENT_EXECUTABLES", FAKE_AGENT.into()),
            ("GITRAPTOR_TEST_TM_NO_FREE_SPACE_FLOOR", "1".into()),
            ("PATH", "/usr/bin:/bin".into()),
        ]
    }

    /// The developer, from their own terminal (a pty, not under an agent) in `cwd`.
    fn developer_in(&self, cwd: &Path, args: &[&str]) -> Output {
        let mut argv = vec!["-q", "/dev/null", RAPTOR];
        argv.extend_from_slice(args);
        Command::new("/usr/bin/script")
            .args(argv)
            .env_clear()
            .envs(self.env())
            .env("LANG", "en_US.UTF-8")
            .current_dir(cwd)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.developer_in(&self.f.root, args);
        assert!(out.status.success(), "{args:?}: {}", text(&out));
        text(&out)
    }

    /// The simulated agent: a copy of this test binary named like an agent, with `argv` as its
    /// child. Its pipes are the child's, so `raptor-mcp` talks to the test through them.
    fn agent_command(&self, argv: &[String], extra: &[(&str, &str)]) -> Command {
        let agent = self.f.root.join(FAKE_AGENT);
        if !agent.exists() {
            gitraptor_testkit::fixture::clone_binary(&std::env::current_exe().unwrap(), &agent);
        }
        let mut cmd = Command::new(&agent);
        cmd.args([
            "fake_agent_entry",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env_clear()
        .envs(self.env())
        .envs(extra.iter().copied())
        .env(FAKE_AGENT_ARGV, serde_json::to_string(argv).unwrap())
        .current_dir(&self.wt);
        cmd
    }

    /// An MCP session of an attributed agent, started in its worktree.
    fn agent_session(&self) -> Mcp {
        let argv = vec![server().to_str().unwrap().to_owned()];
        Mcp::start(self.agent_command(&argv, &[]))
    }

    /// One direct JSON-RPC client process under a fake agent (so it gets the `mcp` profile),
    /// preparing a `create-worktree` per element of `args`: how far each got.
    fn direct_client(&self, args: &[Value]) -> Vec<Value> {
        let exe = std::env::current_exe().unwrap();
        let argv = vec![
            exe.to_str().unwrap().to_owned(),
            "direct_create_worktree_entry".into(),
            "--exact".into(),
            "--nocapture".into(),
            "--test-threads=1".into(),
        ];
        let list = serde_json::to_string(args).unwrap();
        let out = self
            .agent_command(
                &argv,
                &[
                    (DIRECT_ARGS, list.as_str()),
                    (DIRECT_WORKTREE, path(&self.wt)),
                ],
            )
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let answers: Vec<Value> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| {
                let json = l.find('{').map_or("", |at| &l[at..]);
                serde_json::from_str::<Value>(json)
                    .ok()
                    .filter(|v| v.get("stage").is_some())
            })
            .collect();
        assert_eq!(
            answers.len(),
            args.len(),
            "one answer per attempt: {}",
            text(&out)
        );
        answers
    }

    /// The oid of `refs/heads/<branch>` in the repo, when it exists.
    fn branch_oid(&self, branch: &str) -> Option<String> {
        let out = self
            .f
            .git_command(
                &self.repo,
                &[
                    "rev-parse",
                    "--verify",
                    "-q",
                    &format!("refs/heads/{branch}"),
                ],
            )
            .output()
            .unwrap();
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }

    fn refs(&self) -> String {
        self.f.git_in(
            &self.repo,
            &["for-each-ref", "--format=%(refname) %(objectname)"],
        )
    }

    fn worktrees(&self) -> usize {
        self.f
            .git_in(&self.repo, &["worktree", "list", "--porcelain"])
            .lines()
            .filter(|l| l.starts_with("worktree "))
            .count()
    }

    /// The folder `create_worktree` makes for `feat/pagos`: `<parent>/<repo>-feat-pagos`.
    fn folder(&self) -> PathBuf {
        let parent = self.repo.parent().unwrap();
        parent.join(format!(
            "{}-feat-pagos",
            self.repo.file_name().unwrap().to_str().unwrap()
        ))
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        // The daemon is detached: never leave one behind.
        if let Ok(Some(pid)) = running_pid(&ProfileDirs::under_root(&self.f.profile).state) {
            let _ = Command::new("/bin/kill").arg(pid.to_string()).status();
        }
    }
}

/// One MCP session: the server's stdin and, through a reader thread, its stdout. Every read
/// has a deadline.
struct Mcp {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<Value>,
    next: u64,
}

impl Mcp {
    fn start(mut cmd: Command) -> Self {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let (tx, lines) = channel();
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                let json = line.find('{').map_or("", |at| &line[at..]);
                if let Ok(message) = serde_json::from_str::<Value>(json) {
                    let _ = tx.send(message);
                }
            }
        });
        let mut mcp = Self {
            child,
            stdin,
            lines,
            next: 1,
        };
        let id = mcp.send(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "claude-code", "version": "2.1.284"}
            }),
        );
        mcp.read(id);
        mcp.notify("notifications/initialized");
        mcp
    }

    fn write(&mut self, message: Value) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    }

    fn notify(&mut self, method: &str) {
        self.write(json!({"jsonrpc": "2.0", "method": method}));
    }

    fn send(&mut self, method: &str, params: Value) -> u64 {
        let id = self.next;
        self.next += 1;
        self.write(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        id
    }

    fn read(&mut self, id: u64) -> Value {
        loop {
            let message = self
                .lines
                .recv_timeout(DEADLINE)
                .unwrap_or_else(|e| panic!("no answer to request {id}: {e}"));
            if message["id"] == id {
                return message;
            }
        }
    }

    fn call(&mut self, name: &str, arguments: Value) -> Value {
        let id = self.send("tools/call", json!({"name": name, "arguments": arguments}));
        self.read(id)["result"].clone()
    }

    fn create_worktree(&mut self, branch: &str) -> Value {
        self.call("create_worktree", json!({ "branch": branch }))
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn text(out: &Output) -> String {
    [
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    ]
    .concat()
}

fn path(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// The `{code, message, action}` of a refused call, from its text block.
fn refusal(result: &Value) -> Value {
    assert_eq!(result["isError"], true, "{result}");
    serde_json::from_str(result["content"][0]["text"].as_str().unwrap())
        .unwrap_or_else(|e| panic!("the refusal is not JSON ({e}): {result}"))
}

/// A refused call: the stable code, and no ref moved and no folder made.
fn assert_refused_without_effects(
    m: &Machine,
    result: &Value,
    code: &str,
    refs: &str,
    worktrees: usize,
) {
    assert_eq!(refusal(result)["code"], code, "{result}");
    assert_eq!(m.refs(), refs, "a ref moved: {result}");
    assert_eq!(m.worktrees(), worktrees, "a worktree was created: {result}");
    assert!(
        !m.folder().exists() || code == "path-exists",
        "a folder was created"
    );
}

/// Escenario 1: the agent creates the branch from the base and its worktree in the template's
/// place; the answer carries the path, the branch, the session's folder and the fixed notice.
#[test]
fn an_agent_creates_a_branch_and_its_worktree_from_the_base() {
    let m = Machine::new();
    let base = m.f.git(&["rev-parse", "refs/heads/main"]).trim().to_owned();
    // The agent's session is on `feat-a`, which is not the base.
    m.f.git_in(&m.wt, &["commit", "-q", "--allow-empty", "-m", "work"]);
    let mut agent = m.agent_session();

    let result = agent.create_worktree("feat/pagos");

    assert_eq!(result["isError"], false, "{result}");
    let answer = &result["structuredContent"];
    let folder = m.folder();
    assert_eq!(answer["path"]["untrusted"], path(&folder), "{result}");
    assert_eq!(answer["branch"]["untrusted"], "feat/pagos", "{result}");
    assert_eq!(
        answer["session_worktree"]["untrusted"], "wt-shop-feat-a",
        "{result}"
    );
    assert_eq!(answer["next"], NEXT, "{result}");
    assert!(answer["operation_id"].is_string(), "{result}");
    assert_eq!(
        m.branch_oid("feat/pagos").as_deref(),
        Some(base.as_str()),
        "from the base"
    );
    let dot_git = std::fs::read_to_string(folder.join(".git")).expect("the new worktree's .git");
    assert!(dot_git.starts_with("gitdir: "), "{dot_git}");
    assert!(
        dot_git.contains(path(&m.f.repo.join(".git").canonicalize().unwrap())),
        "`.git` points to the repo: {dot_git}"
    );
    // No agent is registered or launched in the new worktree.
    let status = agent.call("status", json!({}));
    assert!(
        !status.to_string().contains("repo-feat-pagos"),
        "no session in the new worktree: {status}"
    );
}

/// Escenarios 2 a 5: each refusal leaves branch and folder as they were.
#[test]
fn the_refusals_of_the_story_have_no_effects() {
    // 2. an invalid name; 3. a branch, a folder and a symlinked parent; 4. no confirmed base.
    let m = Machine::new();
    let mut agent = m.agent_session();
    let (refs, trees) = (m.refs(), m.worktrees());
    let result = agent.create_worktree("--upload-pack=evil");
    assert_refused_without_effects(&m, &result, "invalid-branch", &refs, trees);
    let result = agent.create_worktree("gitraptor/seed");
    assert_refused_without_effects(&m, &result, "invalid-branch", &refs, trees);

    m.f.git(&["branch", "feat/pagos"]);
    let (refs, trees) = (m.refs(), m.worktrees());
    let result = agent.create_worktree("feat/pagos");
    assert_refused_without_effects(&m, &result, "branch-exists", &refs, trees);
    m.f.git(&["branch", "-q", "-D", "feat/pagos"]);

    std::fs::create_dir(m.folder()).unwrap();
    std::fs::write(m.folder().join("keep.txt"), "mine\n").unwrap();
    let (refs, trees) = (m.refs(), m.worktrees());
    let result = agent.create_worktree("feat/pagos");
    assert_refused_without_effects(&m, &result, "path-exists", &refs, trees);
    assert_eq!(
        std::fs::read_to_string(m.folder().join("keep.txt")).unwrap(),
        "mine\n"
    );
    drop(agent);

    // Amended with the coordinator's approval (2026-12-03): the daemon only sees the canonical
    // path of a repo reached through a link, so that case creates at the canonical sibling. The
    // story's symlinked parent is a template whose parent crosses a link: that one is refused.
    let linked = Machine::linked();
    let mut agent = linked.agent_session();
    let result = agent.create_worktree("feat/pagos");
    assert_eq!(
        result["isError"], false,
        "a repo reached through a link creates at its canonical path: {result}"
    );
    assert!(linked.f.root.join("work").join("shop-feat-pagos").is_dir());
    drop(agent);

    let crossing = Machine::symlinked_template();
    let mut agent = crossing.agent_session();
    let (refs, trees) = (crossing.refs(), crossing.worktrees());
    let result = agent.create_worktree("feat/pagos");
    assert_refused_without_effects(&crossing, &result, "invalid-location", &refs, trees);
    assert!(
        !crossing
            .f
            .root
            .join("work")
            .join("shop-feat-pagos")
            .exists()
    );
    assert!(!crossing.folder().exists());

    let early = Machine::without_base();
    let mut agent = early.agent_session();
    let (refs, trees) = (early.refs(), early.worktrees());
    let result = agent.create_worktree("feat/pagos");
    assert_refused_without_effects(&early, &result, "base-unconfirmed", &refs, trees);
}

/// Escenario 7: an agent that speaks to the engine without the MCP gets `not-available-for-layer`
/// for the arguments of the cockpit layer, and nothing is created.
#[test]
fn an_agent_outside_the_mcp_gets_not_available_for_layer() {
    let m = Machine::new();
    let (refs, trees) = (m.refs(), m.worktrees());

    let answers = m.direct_client(&[
        json!({"branch": "feat/pagos", "reuse_branch": true}),
        json!({"branch": "feat/pagos", "seed_copy": true}),
        json!({"branch": "feat/pagos", "path": "/tmp/x"}),
    ]);

    for answer in &answers {
        assert_eq!(
            answer["profile"], "mcp",
            "the agent gets the mcp profile: {answer}"
        );
        assert_eq!(answer["code"], -32014, "{answer}");
        assert_eq!(
            answer["data"]["reason"], "not-available-for-layer",
            "{answer}"
        );
    }
    assert_eq!(m.refs(), refs, "no branch was created");
    assert_eq!(m.worktrees(), trees, "no worktree was created");
    assert!(!m.folder().exists());
}
