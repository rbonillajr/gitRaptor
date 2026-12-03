#![cfg(unix)]
//! US-MCP-019 T004: the production arm of `create-worktree`, through the real executor over a
//! real `DaemonBackend` (the production catalog with a test site), the real Guardrails engine, a
//! real oplog and snapshot store in a temporary profile, and a real repo in a temporary fixture
//! (NFR-01: never this repo, never the real profile). Nothing waits: `git worktree add` runs to
//! its end in the calling thread. Child module of `executor::ops`, attached there with
//! `#[cfg(test)] mod create_worktree_tests;`.
//!
//! The arrange part (profile, oplog, repos, wiring, gate, requester) is the one of
//! `crates/core/tests/us_mcp_009.rs`, which drives the `commit` arm through the same executor.
//! The only seam this file adds is the site (`WorktreeSite`), which the arm receives from the
//! daemon, and a `git` of the test: a script that records its argv, and that can swap or fill
//! the new folder before it runs the real `git`.

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gitraptor_api::Actor;
use gitraptor_api::actor::{AgentKind, AgentOrigin};
use gitraptor_api::catalog::{Layer, OperationId, OperationOutcome, PrepareParams, RunParams};
use gitraptor_api::timemachine::{RequestChannel, ResolvedVia};
use gitraptor_api::worktree_template::PathTemplate;
use gitraptor_git::RefName;
use gitraptor_git::resolve::{ResolveConfig, SystemGit};
use gitraptor_testkit::Fixture;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::CommitEnv;
use super::create_worktree::site::{DaemonSite, Site, WorktreeSite};
use crate::channel::marks::ExecutorMarks;
use crate::channel::peer::SystemProcs;
use crate::channel::requester::{Resolution, Who};
use crate::daemon::{LogLimits, Logger};
use crate::executor::{
    Caller, ExecError, Executed, Executor, GuardrailsGate, PlanError, PrepareInput, RunDone,
    RunEnv, RunInput,
};
use crate::guardrails::registry::GuardRegistry;
use crate::profile::ProfileDirs;
use crate::timemachine::manual::{ManualAsk, ManualCaptured, ManualError};
use crate::timemachine::oplog::{Oplog, Requester, RequesterOrigin};
use crate::timemachine::protected::{
    DaemonBackend, McpRepos, OperationsWiring, ProtectedBackend, RepoHandle, TmRepos,
};

const REPO: &str = "0a1b2c3d-0000-4000-8000-0000000000cc";
const SESSION: &str = "session-1";
const CONNECTION: u64 = 7;

fn system_git() -> SystemGit {
    match gitraptor_git::resolve::resolve(
        &ResolveConfig::for_current_os(None),
        // `Default`, not the type's name: the executor boundary guard forbids it under src/executor.
        &Default::default(),
    ) {
        gitraptor_git::resolve::Resolution::Found { git, .. } => git,
        other => panic!("no Git: {other:?}"),
    }
}

/// Who asks and from which layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// An agent over MCP: layer `mcp`, profile `mcp`, a detected requester.
    Agent,
    /// The developer's cockpit: layer `cockpit`, no `mcp` profile, unattributed.
    Cockpit,
    /// An unattributed caller on a connection with the `mcp` profile, with layer `cockpit`.
    McpProfileCockpit,
}

impl Mode {
    fn layer(self) -> Layer {
        match self {
            Self::Agent => Layer::Mcp,
            Self::Cockpit | Self::McpProfileCockpit => Layer::Cockpit,
        }
    }

    fn caller(self) -> Caller {
        Caller {
            connection: CONNECTION,
            pid: 4_242,
            start_us: 1,
            mcp: self != Self::Cockpit,
        }
    }

    fn resolution(self) -> Resolution {
        match self {
            Self::Agent => Resolution {
                who: Who {
                    actor: Actor::Agent {
                        kind: AgentKind::ClaudeCode,
                        name: None,
                        origin: AgentOrigin::Detected,
                    },
                    requester: Requester::Agent {
                        name: "claude".into(),
                        origin: RequesterOrigin::Detected,
                        session_id: SESSION.into(),
                    },
                },
                via: ResolvedVia::Ancestry,
                executor_operation: None,
                confirmable: false,
            },
            Self::Cockpit | Self::McpProfileCockpit => Resolution {
                who: Who::unattributed(),
                via: ResolvedVia::None,
                executor_operation: None,
                confirmable: true,
            },
        }
    }
}

/// The `git` the arm launches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Script {
    /// The real `git`, as it is.
    Real,
    /// The real `git`, after recording its argv.
    Record,
    /// Replaces the new folder by a link to `<root>/decoy` (the empty folder is gone), then runs
    /// the real `git`.
    SwapForLink,
    /// Writes `keep.txt` in the new folder and fails.
    FailWithContent,
    /// Fails at once.
    FailEmpty,
}

#[derive(Debug, Clone, Copy)]
struct Opts {
    script: Script,
    /// The ceiling is counted by the real `DaemonSite` from the oplog.
    oplog_count: bool,
}

/// What the test site answers; changed between prepare and run to prove the lock re-checks.
#[derive(Clone)]
struct State {
    site: Site,
    floor_ok: bool,
    /// Worktrees of agents, when the oplog does not count them.
    count: usize,
}

struct TestSite {
    state: Mutex<State>,
    counter: Option<DaemonSite>,
}

impl WorktreeSite for TestSite {
    fn site(&self, _repo: &RepoHandle) -> Result<Site, PlanError> {
        Ok(self.state.lock().expect("site").site.clone())
    }

    fn agent_worktrees(&self, repo: &RepoHandle) -> Result<usize, PlanError> {
        match &self.counter {
            Some(counter) => counter.agent_worktrees(repo),
            None => Ok(self.state.lock().expect("site").count),
        }
    }

    fn free_space_ok(&self, _dir: &Path) -> bool {
        self.state.lock().expect("site").floor_ok
    }
}

/// The wire name of a reason, so the test does not depend on the variants it judges.
fn why(result: &Result<Executed, ExecError>) -> String {
    match result {
        Ok(_) => "ok".to_owned(),
        Err(ExecError::Rejected(reason)) => serde_json::to_value(reason)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default(),
        Err(other) => format!("{other:?}"),
    }
}

fn sha12(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect()
}

struct Rig {
    fx: Fixture,
    profile: tempfile::TempDir,
    opts: Opts,
    oplog: Arc<Mutex<Oplog>>,
    backend: DaemonBackend,
    executor: Executor,
    site: Arc<TestSite>,
    marks: Arc<ExecutorMarks>,
    stopping: AtomicBool,
    /// Where the log of the test `git` and the state of the site's logger live.
    aux: PathBuf,
    seq0: i64,
}

impl Rig {
    fn new(opts: Opts) -> Self {
        let fx = Fixture::with_commit(&gitraptor_testkit::fixture::git_from_path());
        // The parent of the repos of the test must be private to its owner and not writable by others.
        std::fs::set_permissions(&fx.root, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let profile = tempfile::tempdir().expect("profile dir");
        let state = {
            let common = fx.repo.join(".git").canonicalize().expect("common dir");
            State {
                site: Site {
                    base: Some(RefName::new("main").expect("ref name")),
                    template: None,
                    protected: vec![profile.path().to_path_buf(), common],
                    main_root: Some(fx.repo.canonicalize().expect("repo root")),
                    home: Some(fx.home.clone()),
                    agent_repo_limit: 32,
                    log: None,
                },
                floor_ok: true,
                count: 0,
            }
        };
        Self::build(fx, profile, opts, state)
    }

    fn build(fx: Fixture, profile: tempfile::TempDir, opts: Opts, state: State) -> Self {
        let dirs = ProfileDirs::under_root(profile.path().join("profile"));
        let (oplog, _) = Oplog::open(&dirs, REPO, 1).expect("oplog");
        let common_dir = fx.repo.join(".git").canonicalize().expect("common dir");
        let repos = Arc::new(TmRepos::new(dirs.clone()));
        repos.insert(REPO, &common_dir, oplog);
        let oplog = repos.oplog(REPO).expect("the oplog of the repo");
        let seq0 = oplog.lock().expect("oplog").last_seq().expect("last_seq");

        let aux = profile.path().join("aux");
        std::fs::create_dir_all(&aux).expect("aux dir");
        let real = system_git();
        let git = match opts.script {
            Script::Real => real,
            script => SystemGit {
                path: write_script(&aux, &real.path, script, &fx.root.join("decoy")),
                version: real.version,
            },
        };
        let mut wiring = OperationsWiring::production_from(&|_| None).with_commit_env(CommitEnv {
            git,
            home: Some(fx.home.clone()),
        });
        let gate: Arc<dyn GuardrailsGate> = Arc::clone(&wiring.gate);
        gate.attach(
            &Arc::new(GuardRegistry::for_profile(dirs.clone())),
            Arc::new(|_entry| true),
        );
        let counter = opts
            .oplog_count
            .then(|| DaemonSite::new(dirs, Arc::clone(&repos)));
        let site = Arc::new(TestSite {
            state: Mutex::new(state),
            counter,
        });
        wiring.catalog.attach_site(site.clone());
        wiring.prior_deadline = Duration::from_secs(10);
        let backend = DaemonBackend::new(repos, wiring, Arc::new(McpRepos::new([REPO.to_owned()])));
        Self {
            fx,
            profile,
            opts,
            oplog,
            backend,
            executor: Executor::new(gate),
            site,
            marks: Arc::new(ExecutorMarks::default()),
            stopping: AtomicBool::new(false),
            aux,
            seq0,
        }
    }

    /// The daemon restarted on the same profile: new repos, oplog, backend, executor and site.
    fn restart(self) -> Self {
        let Self {
            fx,
            profile,
            opts,
            site,
            oplog,
            backend,
            executor,
            ..
        } = self;
        let state = site.state.lock().expect("site").clone();
        drop((oplog, backend, executor, site));
        Self::build(fx, profile, opts, state)
    }

    fn set(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.site.state.lock().expect("site"));
    }

    fn params(branch: &str) -> Map<String, Value> {
        let mut args = Map::new();
        args.insert("branch".into(), json!(branch));
        args
    }

    fn prepare(&self, mode: Mode, args: Map<String, Value>) -> Result<String, ExecError> {
        let params = PrepareParams {
            operation: OperationId::CreateWorktree,
            worktree: None,
            args,
            surface: None,
            session_env: Vec::new(),
        };
        let repo = self
            .backend
            .repo_of(&self.fx.repo)
            .expect("the repo is observed");
        let resolution = mode.resolution();
        self.executor
            .prepare(
                &self.backend,
                PrepareInput {
                    caller: mode.caller(),
                    resolution: &resolution,
                    layer: mode.layer(),
                    channel: if mode != Mode::Cockpit {
                        RequestChannel::Mcp
                    } else {
                        RequestChannel::Cli
                    },
                    params: &params,
                    repo,
                    confirm_refusal: None,
                },
            )
            .map(|p| p.plan_id)
    }

    fn run(&self, mode: Mode, plan_id: &str) -> Result<Executed, ExecError> {
        self.run_with(mode, plan_id, &|| {})
    }

    /// `run`, with `before_step` called from the engine mark: after the plan was redone under
    /// the lock and before the step.
    fn run_with(
        &self,
        mode: Mode,
        plan_id: &str,
        before_step: &(dyn Fn() + Sync),
    ) -> Result<Executed, ExecError> {
        let params = RunParams {
            plan_id: plan_id.to_owned(),
            accepted_warnings: Vec::new(),
            confirmation: None,
        };
        let resolution = mode.resolution();
        let again = || Ok((mode.resolution(), mode.layer(), None));
        let capture = |ask: &ManualAsk| {
            Ok::<_, ManualError>(ManualCaptured {
                snapshot_id: "00000000-0000-4000-8000-000000000001".into(),
                worktree: ask.worktree.clone(),
            })
        };
        let engine_mark = |_repo: &str, _worktrees: &[PathBuf]| {
            before_step();
            Some(1)
        };
        let after_step = |_repo: &str, _worktrees: &[PathBuf], _operation: &str| {};
        let publish = |_kind: &str, _data| {};
        let env = RunEnv {
            marks: &self.marks,
            procs: &SystemProcs,
            stopping: &self.stopping,
            prior_deadline: Duration::from_secs(10),
            engine_mark: &engine_mark,
            engine: None,
            after_step: &after_step,
            publish: &publish,
            capture: &capture,
        };
        match self.executor.run_any(
            &self.backend,
            RunInput {
                caller: mode.caller(),
                resolution: &resolution,
                params: &params,
                resolve_again: &again,
                rescope: &|_repo: &RepoHandle| Ok(()),
            },
            &env,
        ) {
            Ok(RunDone::Protected(done)) => Ok(done),
            Ok(other) => panic!("create-worktree did not run as a protected operation: {other:?}"),
            Err(e) => Err(e),
        }
    }

    /// Prepares and runs `branch`.
    fn create(&self, mode: Mode, branch: &str) -> Result<Executed, ExecError> {
        let plan = self.prepare(mode, Self::params(branch))?;
        self.run(mode, &plan)
    }

    fn git(&self, args: &[&str]) -> String {
        self.fx.git(args)
    }

    /// The oid `refs/heads/<branch>` points to, when it exists.
    fn branch_oid(&self, branch: &str) -> Option<String> {
        let out = self
            .fx
            .git_command(
                &self.fx.repo,
                &[
                    "rev-parse",
                    "--verify",
                    "-q",
                    &format!("refs/heads/{branch}"),
                ],
            )
            .output()
            .expect("git runs");
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }

    fn refs(&self) -> String {
        self.git(&["for-each-ref", "--format=%(refname) %(objectname)"])
    }

    fn seq(&self) -> i64 {
        self.oplog
            .lock()
            .expect("oplog")
            .last_seq()
            .expect("last_seq")
    }

    /// The default path of `branch`: `<parent>/<repo>-<branch with / as ->`.
    fn default_path(&self, branch: &str) -> PathBuf {
        self.fx
            .root
            .join(format!("repo-{}", branch.replace('/', "-")))
    }

    /// "Nothing is created" of the story: no branch, no folder at `folder`, the oplog where it
    /// was and no other ref moved.
    fn assert_nothing_created(&self, branch: &str, folder: &Path, refs_before: &str, what: &str) {
        assert_eq!(
            self.branch_oid(branch),
            None,
            "{what}: the branch was created"
        );
        assert!(
            std::fs::symlink_metadata(folder).is_err(),
            "{what}: the folder {} was created",
            folder.display()
        );
        assert_eq!(self.refs(), refs_before, "{what}: a ref moved");
        assert_eq!(self.seq(), self.seq0, "{what}: the oplog advanced");
    }

    /// The argv of every `git` the arm launched, one `Vec` per launch.
    fn launches(&self) -> Vec<Vec<String>> {
        std::fs::read_to_string(self.aux.join("git.log"))
            .unwrap_or_default()
            .lines()
            .map(|l| {
                l.split('\t')
                    .filter(|a| !a.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .collect()
    }
}

/// A `git` for the arm: records its argv in `<aux>/git.log` (tab separated), does what `script`
/// says to the new folder (the path that follows `-b <branch>`), and runs `real` unless it fails.
fn write_script(aux: &Path, real: &Path, script: Script, decoy: &Path) -> PathBuf {
    let before = match script {
        Script::Real | Script::Record => String::new(),
        Script::SwapForLink => format!(
            "/bin/rmdir \"$path\"\n/bin/mkdir -p \"{d}\"\n/bin/ln -s \"{d}\" \"$path\"\n",
            d = decoy.display()
        ),
        Script::FailWithContent => "echo mine > \"$path/keep.txt\"\nexit 1\n".to_owned(),
        Script::FailEmpty => "exit 1\n".to_owned(),
    };
    let body = format!(
        "#!/bin/sh\n\
         for a in \"$@\"; do printf '%s\\t' \"$a\" >> \"{log}\"; done; printf '\\n' >> \"{log}\"\n\
         path=\"\"; prev=\"\"; prev2=\"\"\n\
         for a in \"$@\"; do\n  if [ \"$prev2\" = \"-b\" ]; then path=\"$a\"; fi\n  prev2=\"$prev\"; prev=\"$a\"\ndone\n\
         {before}exec \"{real}\" \"$@\"\n",
        log = aux.join("git.log").display(),
        real = real.display()
    );
    let path = aux.join("git-wrapper.sh");
    std::fs::write(&path, body).expect("script");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    path
}

fn rig() -> Rig {
    Rig::new(Opts {
        script: Script::Real,
        oplog_count: false,
    })
}

fn recording() -> Rig {
    Rig::new(Opts {
        script: Script::Record,
        oplog_count: false,
    })
}

/// A second commit on `work-x`, so that HEAD is not the base.
fn move_head_off_the_base(rig: &Rig) -> (String, String) {
    let base = rig.git(&["rev-parse", "refs/heads/main"]).trim().to_owned();
    rig.git(&["checkout", "-q", "-b", "work-x"]);
    rig.fx.write("c.txt", "gamma\n");
    rig.git(&["add", "c.txt"]);
    rig.git(&["commit", "-q", "-m", "work"]);
    let head = rig.git(&["rev-parse", "HEAD"]).trim().to_owned();
    assert_ne!(base, head, "the fixture put HEAD on another commit");
    (base, head)
}

// ----- B1 ----------------------------------------------------------------------------------

/// ⛔4.1: the branch starts at the confirmed base's oid, never at the caller's HEAD.
#[test]
fn the_branch_starts_at_the_confirmed_base_not_at_head() {
    let rig = rig();
    let (base, head) = move_head_off_the_base(&rig);

    let done = rig
        .create(Mode::Agent, "feat/pagos")
        .unwrap_or_else(|e| panic!("an agent creates feat/pagos from the confirmed base: {e:?}"));

    assert_eq!(
        rig.branch_oid("feat/pagos").as_deref(),
        Some(base.as_str()),
        "the branch must start at main (the confirmed base), not at HEAD ({head})"
    );
    assert_eq!(done.result, OperationOutcome::Done);
    assert_eq!(
        done.outcome.output.changed_refs,
        ["refs/heads/feat/pagos".to_owned()],
        "the step reports the ref it created"
    );
    let folder = rig.default_path("feat/pagos");
    assert!(
        folder.is_dir(),
        "with no template the folder is <parent>/<repo>-<branch>: {}",
        folder.display()
    );
    let dot_git = std::fs::read_to_string(folder.join(".git")).expect("`.git` of the new worktree");
    let common = rig.fx.repo.join(".git").canonicalize().expect("common dir");
    assert!(
        dot_git.starts_with("gitdir: ")
            && dot_git.contains(&format!("{}/worktrees/", common.display())),
        "its `.git` points into the repo's worktrees: {dot_git}"
    );
    assert_eq!(
        rig.git(&["rev-parse", "HEAD"]).trim(),
        head,
        "the caller's worktree did not move"
    );
}

#[test]
fn without_a_confirmed_base_nothing_is_created() {
    let rig = rig();
    rig.set(|s| s.site.base = None);
    let refs = rig.refs();

    let result = rig.create(Mode::Agent, "feat/pagos");

    assert_eq!(why(&result), "base-unconfirmed", "no confirmed base");
    rig.assert_nothing_created(
        "feat/pagos",
        &rig.default_path("feat/pagos"),
        &refs,
        "without a confirmed base",
    );
}

/// D11: the base is confirmed but has no local branch: only `refs/remotes/origin/main` exists.
/// It is refused, and the remote ref is never used.
#[test]
fn a_missing_local_base_is_base_missing_and_never_uses_the_remote() {
    let rig = rig();
    let (base, _) = move_head_off_the_base(&rig);
    rig.git(&["update-ref", "refs/remotes/origin/main", &base]);
    rig.git(&["branch", "-q", "-D", "main"]);
    let refs = rig.refs();
    assert!(
        refs.contains("refs/remotes/origin/main") && !refs.contains("refs/heads/main "),
        "the fixture has only the remote base: {refs}"
    );

    let result = rig.create(Mode::Agent, "feat/pagos");

    assert_eq!(why(&result), "base-missing", "a base with no local branch");
    rig.assert_nothing_created(
        "feat/pagos",
        &rig.default_path("feat/pagos"),
        &refs,
        "a missing local base",
    );
    assert!(
        !refs.contains("refs/heads/feat/pagos"),
        "a branch was started from the remote: {refs}"
    );
}

/// D2 and the plan: the path comes from the template; the step runs `git worktree add -b` and
/// nothing else, with a fixed argv and no shell.
#[test]
fn the_step_only_runs_git_worktree_add() {
    let rig = recording();
    let base = rig.git(&["rev-parse", "refs/heads/main"]).trim().to_owned();

    rig.create(Mode::Agent, "feat/pagos")
        .unwrap_or_else(|e| panic!("create feat/pagos: {e:?}"));

    let launches = rig.launches();
    assert_eq!(
        launches.len(),
        1,
        "the arm launches exactly one git (worktree add): {launches:?}"
    );
    let argv = &launches[0];
    let folder = rig.default_path("feat/pagos");
    let tail: Vec<&str> = argv.iter().map(String::as_str).collect();
    let wanted = [
        "worktree",
        "add",
        "-b",
        "feat/pagos",
        folder.to_str().expect("utf-8 path"),
        base.as_str(),
    ];
    assert!(
        tail.windows(wanted.len()).any(|w| w == wanted),
        "the argv carries `worktree add -b <branch> <path> <base oid>`: {argv:?}"
    );
    assert!(
        !tail.contains(&"sh"),
        "`sh` must not be in the argv: {argv:?}"
    );
    // Amended with the coordinator's approval (2026-12-03): the mandatory executor
    // (`UserOp::WorktreeAdd`) always puts its hardening `-c` pairs before the subcommand. Before
    // `worktree` only those exact pairs (and the repo's `--git-dir`/`--work-tree`) may appear,
    // none carrying the branch; from `worktree add` on, no `-c` and no forcing flag.
    const HARDENING: &[&str] = &[
        "core.fsmonitor=false",
        "core.pager=cat",
        "credential.helper=",
        "submodule.recurse=false",
        "core.useReplaceRefs=false",
        "gc.auto=0",
        "maintenance.auto=false",
        "rebase.updateRefs=false",
        "rebase.autoStash=false",
        "rebase.autoSquash=false",
        "color.ui=false",
        "trace2.normalTarget=",
        "trace2.eventTarget=",
        "trace2.perfTarget=",
        "protocol.allow=never",
    ];
    const EDITOR_KEYS: &[&str] = &["core.editor=", "sequence.editor="];
    let sub = tail
        .iter()
        .position(|w| *w == "worktree")
        .expect("the argv has the worktree subcommand");
    let mut i = 0;
    while i < sub {
        let word = tail[i];
        if word == "-c" {
            let pair = tail.get(i + 1).copied().unwrap_or_default();
            let allowed =
                HARDENING.contains(&pair) || EDITOR_KEYS.iter().any(|k| pair.starts_with(k));
            assert!(
                allowed && !pair.contains("feat/pagos") && !pair.contains("pagos"),
                "`-c {pair}` is not a hardening pair of the executor: {argv:?}"
            );
            i += 2;
        } else {
            assert!(
                word.starts_with("--git-dir=") || word.starts_with("--work-tree="),
                "`{word}` before the subcommand is not the executor's: {argv:?}"
            );
            assert!(
                !word.contains("pagos"),
                "the branch reaches the argv before the subcommand: {argv:?}"
            );
            i += 1;
        }
    }
    for forbidden in ["-B", "-c", "--force", "-f", "--detach"] {
        assert!(
            !tail[sub..].contains(&forbidden),
            "`{forbidden}` must not follow `worktree add`: {argv:?}"
        );
    }
}

/// The path of the answer is the template's, canonical, and the branch is the short name; what
/// `raptor-mcp` adds (the session's folder, the fixed `next`) is checked in its own tests.
#[test]
fn the_answer_has_path_branch_session_and_next() {
    let rig = rig();
    rig.set(|s| s.site.template = PathTemplate::parse("<padre>/wt-<rama>").ok());
    assert!(
        rig.site.state.lock().expect("site").site.template.is_some(),
        "`<padre>/wt-<rama>` is a valid template"
    );

    let done = rig
        .create(Mode::Agent, "feat/pagos")
        .unwrap_or_else(|e| panic!("create feat/pagos with a template: {e:?}"));

    let folder = rig.fx.root.join("wt-feat-pagos");
    assert!(
        folder.join(".git").is_file(),
        "the worktree is at the template's path: {}",
        folder.display()
    );
    assert_eq!(
        folder.canonicalize().expect("canonical"),
        folder,
        "the path is canonical"
    );
    assert_eq!(
        done.outcome.output.changed_refs,
        ["refs/heads/feat/pagos".to_owned()],
        "the branch is reported by its ref"
    );
    assert_eq!(done.layer, Layer::Mcp);
    // No agent is registered or launched by creating the worktree: the repo's worktrees are the
    // caller's and the new one.
    let listed = rig.git(&["worktree", "list", "--porcelain"]);
    assert_eq!(
        listed
            .lines()
            .filter(|l| l.starts_with("worktree "))
            .count(),
        2,
        "{listed}"
    );
}

// ----- X1 ----------------------------------------------------------------------------------

#[test]
fn an_existing_branch_or_case_variant_is_branch_exists() {
    let rig = rig();
    rig.git(&["branch", "feat/pagos"]);
    let refs = rig.refs();
    for requested in [
        "feat/pagos",
        // A case variant: two branches that differ only in case clash on a case-insensitive disk.
        "Feat/Pagos",
        "FEAT/PAGOS",
        // The existing branch is a folder prefix of the requested one, and the other way round.
        "feat/pagos/sub",
        "feat",
    ] {
        let result = rig.create(Mode::Agent, requested);
        assert_eq!(
            why(&result),
            "branch-exists",
            "`{requested}` clashes with the existing `feat/pagos`"
        );
        // `rev-parse refs/heads/Feat/Pagos` finds `feat/pagos` on a case-insensitive disk, so
        // what proves that nothing was created is that no ref moved, the folder is not there
        // and the oplog stayed.
        assert_eq!(rig.refs(), refs, "requesting `{requested}`: a ref moved");
        assert!(
            std::fs::symlink_metadata(rig.default_path(requested)).is_err(),
            "requesting `{requested}`: a folder was created"
        );
        assert_eq!(
            rig.seq(),
            rig.seq0,
            "requesting `{requested}`: the oplog advanced"
        );
    }
    // An unrelated name still goes through: the rule is about clashes, not about a closed door.
    rig.create(Mode::Agent, "fix/other")
        .unwrap_or_else(|e| panic!("an unrelated branch is created: {e:?}"));
}

#[test]
fn an_existing_folder_is_path_exists() {
    let rig = rig();
    let folder = rig.default_path("feat/pagos");
    std::fs::create_dir(&folder).expect("existing folder");
    std::fs::write(folder.join("keep.txt"), "mine\n").expect("content");
    let before = std::fs::symlink_metadata(&folder).expect("lstat");
    let refs = rig.refs();

    let result = rig.create(Mode::Agent, "feat/pagos");

    assert_eq!(why(&result), "new-path-exists", "the folder already exists");
    let after = std::fs::symlink_metadata(&folder).expect("the folder is still there");
    assert_eq!(
        (before.dev(), before.ino()),
        (after.dev(), after.ino()),
        "the folder is the same one"
    );
    assert_eq!(
        std::fs::read_to_string(folder.join("keep.txt")).expect("content"),
        "mine\n",
        "its content did not change"
    );
    assert_eq!(rig.branch_oid("feat/pagos"), None, "no branch was created");
    assert_eq!(rig.refs(), refs);
    assert_eq!(rig.seq(), rig.seq0, "the oplog did not advance");
}

/// Only an existing path is `new-path-exists`; a parent that is a link, or a folder inside a
/// protected root, is `new-path-refused` ("the location does not serve").
#[test]
fn a_symlinked_parent_is_invalid_location() {
    let rig = rig();
    let work = rig.fx.root.join("work");
    std::fs::create_dir(&work).expect("work");
    std::fs::set_permissions(&work, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let link = rig.fx.root.join("link");
    std::os::unix::fs::symlink(&work, &link).expect("link");
    rig.set(|s| s.site.main_root = Some(link.join("repo")));
    let refs = rig.refs();

    let result = rig.create(Mode::Agent, "feat/pagos");

    assert_eq!(
        why(&result),
        "new-path-refused",
        "a symlinked parent is not a valid location"
    );
    assert!(
        std::fs::symlink_metadata(work.join("repo-feat-pagos")).is_err(),
        "nothing was created behind the link"
    );
    assert_eq!(rig.branch_oid("feat/pagos"), None, "no branch was created");
    assert_eq!(rig.refs(), refs);
    assert_eq!(rig.seq(), rig.seq0, "the oplog did not advance");

    // A path inside a protected root is refused as well.
    let rig = rig_with_protected_root();
    let refs = rig.refs();
    let result = rig.create(Mode::Agent, "feat/pagos");
    assert_eq!(
        why(&result),
        "new-path-refused",
        "a new worktree inside a protected root"
    );
    rig.assert_nothing_created(
        "feat/pagos",
        &rig.default_path("feat/pagos"),
        &refs,
        "inside a protected root",
    );
}

fn rig_with_protected_root() -> Rig {
    let rig = rig();
    let root = rig.fx.root.clone();
    rig.set(|s| s.site.protected.push(root));
    rig
}

// ----- T1 ----------------------------------------------------------------------------------

/// The folder appears after the plan was redone under the lock and before the step (inside the
/// engine mark): only the step's own check can stop it, before any `git` is launched.
#[test]
fn a_path_that_appears_before_the_step_stops_it_before_git() {
    let rig = recording();
    let plan = rig
        .prepare(Mode::Agent, Rig::params("feat/pagos"))
        .unwrap_or_else(|e| panic!("prepare feat/pagos: {e:?}"));
    let folder = rig.default_path("feat/pagos");
    let appear = || {
        std::fs::create_dir(&folder).expect("the folder appears");
        std::fs::write(folder.join("keep.txt"), "mine\n").expect("content");
    };

    let result = rig.run_with(Mode::Agent, &plan, &appear);

    assert!(
        matches!(result, Err(ExecError::Protected(_))),
        "the step must stop itself (its own path check), got {}",
        why(&result)
    );
    assert!(
        rig.launches().is_empty(),
        "no git was launched: {:?}",
        rig.launches()
    );
    assert_eq!(rig.branch_oid("feat/pagos"), None, "no branch was created");
    assert_eq!(
        std::fs::read_to_string(folder.join("keep.txt")).expect("content"),
        "mine\n",
        "the folder that appeared is untouched"
    );
}

/// A link put where the step's folder was, after the `mkdir`: Git runs, the check afterwards
/// finds another folder and fails, and nothing is deleted.
#[test]
fn a_symlink_swapped_in_after_mkdir_fails_the_post_check() {
    let rig = Rig::new(Opts {
        script: Script::SwapForLink,
        oplog_count: false,
    });
    let folder = rig.default_path("feat/pagos");

    let result = rig.create(Mode::Agent, "feat/pagos");

    assert!(
        matches!(result, Err(ExecError::Protected(_))),
        "the step must fail its check afterwards, got {}",
        why(&result)
    );
    let link = std::fs::symlink_metadata(&folder).expect("the link was not deleted");
    assert!(
        link.file_type().is_symlink(),
        "what the step found there is still there"
    );
    assert_eq!(
        std::fs::read_link(&folder).expect("link"),
        rig.fx.root.join("decoy"),
        "the link still points where it did"
    );
    assert!(
        rig.fx.root.join("decoy").is_dir(),
        "the link's target was not deleted"
    );
}

/// ⛔4.2: a failed `git` never deletes content; only an empty folder the step made is removed.
#[test]
fn a_failed_git_never_removes_content() {
    let rig = Rig::new(Opts {
        script: Script::FailWithContent,
        oplog_count: false,
    });
    let folder = rig.default_path("feat/pagos");

    let result = rig.create(Mode::Agent, "feat/pagos");

    assert!(result.is_err(), "git failed, so the operation fails");
    assert_eq!(
        std::fs::read_to_string(folder.join("keep.txt")).unwrap_or_default(),
        "mine\n",
        "the content a failed git left is still there"
    );

    // With nothing in it, the folder the step made is removed (never recursively).
    let rig = Rig::new(Opts {
        script: Script::FailEmpty,
        oplog_count: false,
    });
    let folder = rig.default_path("feat/pagos");
    let result = rig.create(Mode::Agent, "feat/pagos");
    assert!(result.is_err(), "git failed, so the operation fails");
    assert!(
        std::fs::symlink_metadata(&folder).is_err(),
        "an empty folder of the failed step is removed"
    );
}

// ----- A1 ----------------------------------------------------------------------------------

#[test]
fn below_the_free_space_floor_an_agent_creates_nothing() {
    let rig = rig();
    let refs = rig.refs();
    rig.set(|s| s.floor_ok = false);

    let result = rig.create(Mode::Agent, "feat/pagos");

    assert_eq!(why(&result), "no-free-space", "below the floor");
    rig.assert_nothing_created(
        "feat/pagos",
        &rig.default_path("feat/pagos"),
        &refs,
        "below the free-space floor",
    );

    // Also under the lock: the disk fills between prepare and run.
    rig.set(|s| s.floor_ok = true);
    let plan = rig
        .prepare(Mode::Agent, Rig::params("feat/pagos"))
        .unwrap_or_else(|e| panic!("prepare with space: {e:?}"));
    rig.set(|s| s.floor_ok = false);
    let result = rig.run(Mode::Agent, &plan);
    assert!(
        matches!(why(&result).as_str(), "no-free-space" | "state-changed"),
        "the floor is checked again under the lock, got {}",
        why(&result)
    );
    rig.assert_nothing_created(
        "feat/pagos",
        &rig.default_path("feat/pagos"),
        &refs,
        "below the floor under the lock",
    );
}

/// D18: the ceiling is counted from the oplog, so a restart of the daemon does not reset it, and
/// a removed worktree frees a place.
#[test]
fn the_repo_ceiling_counts_from_the_oplog_and_survives_a_restart() {
    let rig = Rig::new(Opts {
        script: Script::Real,
        oplog_count: true,
    });
    rig.set(|s| s.site.agent_repo_limit = 2);
    for branch in ["feat/a", "feat/b"] {
        rig.create(Mode::Agent, branch)
            .unwrap_or_else(|e| panic!("`{branch}` is under the ceiling of 2: {e:?}"));
    }
    let refs = rig.refs();

    let third = rig.create(Mode::Agent, "feat/c");
    assert_eq!(
        why(&third),
        "repo-worktree-limit",
        "the third worktree of agents"
    );
    rig.assert_creates_nothing_more("feat/c", &refs);

    let rig = rig.restart();
    let again = rig.create(Mode::Agent, "feat/c");
    assert_eq!(
        why(&again),
        "repo-worktree-limit",
        "the ceiling survives a restart of the daemon: it is counted from the oplog"
    );
    rig.assert_creates_nothing_more("feat/c", &refs);

    // Removing a worktree frees a place.
    let gone = rig.default_path("feat/a");
    rig.git(&["worktree", "remove", gone.to_str().expect("utf-8")]);
    rig.create(Mode::Agent, "feat/c")
        .unwrap_or_else(|e| panic!("after removing a worktree a new one is created: {e:?}"));
    assert!(rig.branch_oid("feat/c").is_some());
}

impl Rig {
    fn assert_creates_nothing_more(&self, branch: &str, refs_before: &str) {
        assert_eq!(self.branch_oid(branch), None, "`{branch}` was created");
        assert!(
            std::fs::symlink_metadata(self.default_path(branch)).is_err(),
            "the folder of `{branch}` was created"
        );
        assert_eq!(self.refs(), refs_before, "a ref moved");
    }
}

/// D17, D20 (M-01, L-02): an agent cannot use the namespace `gitraptor/` nor characters out of
/// `[A-Za-z0-9._/-]`; the cockpit layer outside the `mcp` profile can create `gitraptor/seed`.
#[test]
fn an_agent_cannot_use_the_gitraptor_namespace() {
    let rig = rig();
    let refs = rig.refs();
    for branch in [
        "gitraptor/seed",
        "GitRaptor/x",
        "gitraptor",
        "GITRAPTOR/a/b",
        "feat/pagós",
        "feat/a-é",
    ] {
        let result = rig.create(Mode::Agent, branch);
        assert_eq!(why(&result), "invalid-branch", "`{branch}` for an agent");
        rig.assert_nothing_created(
            branch,
            &rig.default_path(branch),
            &refs,
            &format!("`{branch}` for an agent"),
        );
    }

    let done = rig.create(Mode::Cockpit, "gitraptor/seed");
    assert!(
        done.is_ok(),
        "the cockpit layer outside the mcp profile creates gitraptor/seed: {}",
        why(&done)
    );
    assert!(rig.branch_oid("gitraptor/seed").is_some());
}

// ----- G1 ----------------------------------------------------------------------------------

/// D19 (L-01): every log line of `create-worktree` has an operation or plan id and a reason of a
/// closed vocabulary, and the branch and the path appear only as 12-hex hashes.
#[test]
fn logs_carry_ids_and_hashes_never_branch_or_path() {
    let rig = rig();
    let state_dir = rig.aux.join("state");
    std::fs::create_dir_all(&state_dir).expect("state dir");
    let logger = Logger::open(&state_dir, LogLimits::default()).expect("logger");
    // A name only the cockpit layer may use, and a path under the home.
    let branch = "feat/pagós-é\u{202e}x";
    let home_template = format!("{}/wt/<rama>", rig.fx.home.display());
    std::fs::create_dir_all(rig.fx.home.join("wt")).expect("home wt");
    std::fs::set_permissions(
        rig.fx.home.join("wt"),
        std::fs::Permissions::from_mode(0o755),
    )
    .expect("chmod");
    rig.set(|s| {
        s.site.log = Some(logger.clone());
        s.site.template = PathTemplate::parse(&home_template).ok();
    });

    // A creation, and a refusal of the same name.
    let done = rig.create(Mode::Cockpit, "feat/pagos-é");
    let refused = rig.create(Mode::Cockpit, "feat/pagos-é");
    assert!(done.is_ok(), "the creation: {}", why(&done));
    assert_eq!(why(&refused), "branch-exists", "the second one is refused");
    logger.flush();

    let text = std::fs::read_to_string(state_dir.join(crate::daemon::LOG_FILE)).unwrap_or_default();
    assert!(
        !text.trim().is_empty(),
        "create-worktree logs nothing: {text:?}"
    );
    let folder = rig.fx.home.join("wt").join("feat-pagos-é");
    let sha = |line: &str| {
        line.split_whitespace().any(|w| {
            w.strip_prefix("branch_sha=")
                .is_some_and(|h| h.len() == 12 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        })
    };
    let (mut steps, mut rejections) = (0, 0);
    for line in text.lines() {
        for secret in [
            "pagós",
            "feat/pagos",
            "feat-pagos",
            branch,
            rig.fx.home.to_str().expect("utf-8"),
            folder.to_str().expect("utf-8"),
        ] {
            assert!(
                !line.contains(secret),
                "a log line carries `{secret}` in clear: {line}"
            );
        }
        assert!(line.contains("reason="), "a log line has no reason: {line}");
        if line.contains("operation_id=") {
            steps += 1;
        } else {
            // A plan rejection has no operation or plan: only the reason and the branch hash.
            rejections += 1;
            assert!(
                !line.contains("plan_id=") && sha(line),
                "a rejection logs only reason and branch_sha: {line}"
            );
        }
    }
    assert!(
        steps > 0,
        "a step line with operation_id and reason is missing: {text}"
    );
    assert!(
        rejections > 0,
        "a rejection line with reason and branch_sha is missing: {text}"
    );
    let canonical = folder.canonicalize().unwrap_or(folder);
    for (key, value) in [
        ("branch_sha", sha12("feat/pagos-é")),
        ("path_sha", sha12(canonical.to_str().expect("utf-8"))),
    ] {
        assert!(
            text.contains(&format!("{key}={value}")),
            "the log must carry {key}={value} (12 hex of the SHA-256 of the exact text): {text}"
        );
    }
}

/// T1: the path the plan was made for changes before `run` (the template now points elsewhere):
/// the plan the executor redoes under the lock no longer matches, and nothing is created.
#[test]
fn a_path_changed_between_prepare_and_run_is_state_changed() {
    let rig = recording();
    let refs = rig.refs();
    let plan = rig
        .prepare(Mode::Agent, Rig::params("feat/pagos"))
        .unwrap_or_else(|e| panic!("prepare feat/pagos: {e:?}"));
    rig.set(|s| s.site.template = PathTemplate::parse("<padre>/moved-<rama>").ok());
    assert!(
        rig.site.state.lock().expect("site").site.template.is_some(),
        "`<padre>/moved-<rama>` is a valid template"
    );

    let result = rig.run(Mode::Agent, &plan);

    assert_eq!(
        why(&result),
        "state-changed",
        "the path is in the fingerprint: a change under the lock is `state-changed`"
    );
    assert!(rig.launches().is_empty(), "no git was launched");
    rig.assert_nothing_created(
        "feat/pagos",
        &rig.default_path("feat/pagos"),
        &refs,
        "a path changed under the lock",
    );
    assert!(std::fs::symlink_metadata(rig.fx.root.join("moved-feat-pagos")).is_err());
}

/// D18 amended, D21: an agent requester gets the floor and the ceiling; an unattributed caller on
/// a connection with the `mcp` profile gets `unattributed-without-cockpit` and nothing is created.
#[test]
fn the_floor_and_ceiling_apply_to_the_mcp_profile_with_cockpit_layer() {
    let rig = rig();
    let refs = rig.refs();
    rig.set(|s| s.floor_ok = false);
    assert_eq!(
        why(&rig.create(Mode::Agent, "feat/pagos")),
        "no-free-space",
        "an agent requester below the floor"
    );
    rig.set(|s| {
        s.floor_ok = true;
        s.site.agent_repo_limit = 2;
        s.count = 2;
    });
    assert_eq!(
        why(&rig.create(Mode::Agent, "feat/pagos")),
        "repo-worktree-limit",
        "an agent requester at the ceiling"
    );
    rig.assert_nothing_created(
        "feat/pagos",
        &rig.default_path("feat/pagos"),
        &refs,
        "an agent at the floor or the ceiling",
    );
    rig.set(|s| s.count = 0);
    assert_eq!(
        why(&rig.create(Mode::McpProfileCockpit, "feat/pagos")),
        "unattributed-without-cockpit",
        "the mcp profile with no attributed requester"
    );
    rig.assert_nothing_created(
        "feat/pagos",
        &rig.default_path("feat/pagos"),
        &refs,
        "the mcp profile with an unattributed requester",
    );
}
