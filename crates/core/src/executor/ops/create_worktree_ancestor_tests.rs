#![cfg(unix)]
//! The step of `create-worktree` against an ancestor of its path swapped for a link after its
//! last check and before `create_dir`: `lstat` resolves the parents, so only resolving the whole
//! path catches it. The step must fail with no worktree registered, no branch left created and
//! the link's target untouched. Real executor, production catalog with a test site, real Git,
//! temporary repo and profile (NFR-01). Child module of `executor::ops`.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use gitraptor_api::Actor;
use gitraptor_api::actor::{AgentKind, AgentOrigin};
use gitraptor_api::catalog::{Layer, OperationId, PrepareParams, RunParams};
use gitraptor_api::timemachine::{RequestChannel, ResolvedVia};
use gitraptor_api::worktree_template::PathTemplate;
use gitraptor_git::RefName;
use gitraptor_git::resolve::{ResolveConfig, SystemGit};
use gitraptor_testkit::Fixture;
use serde_json::{Map, json};

use super::CommitEnv;
use super::create_worktree::BEFORE_MKDIR;
use super::create_worktree::site::{Site, WorktreeSite};
use crate::channel::marks::ExecutorMarks;
use crate::channel::peer::SystemProcs;
use crate::channel::requester::{Resolution, Who};
use crate::executor::{
    Caller, ExecError, Executor, GuardrailsGate, PlanError, PrepareInput, RunDone, RunEnv, RunInput,
};
use crate::guardrails::registry::GuardRegistry;
use crate::profile::ProfileDirs;
use crate::timemachine::manual::{ManualAsk, ManualCaptured, ManualError};
use crate::timemachine::oplog::{Oplog, Requester, RequesterOrigin};
use crate::timemachine::protected::{
    DaemonBackend, McpRepos, OperationsWiring, ProtectedBackend, RepoHandle, TmRepos,
};

const REPO: &str = "0a1b2c3d-0000-4000-8000-0000000000dd";

struct FixedSite(Site);

impl WorktreeSite for FixedSite {
    fn site(&self, _repo: &RepoHandle) -> Result<Site, PlanError> {
        Ok(self.0.clone())
    }
    fn agent_worktrees(&self, _repo: &RepoHandle) -> Result<usize, PlanError> {
        Ok(0)
    }
    fn free_space_ok(&self, _dir: &Path) -> bool {
        true
    }
}

fn system_git() -> SystemGit {
    match gitraptor_git::resolve::resolve(&ResolveConfig::for_current_os(None), &Default::default())
    {
        gitraptor_git::resolve::Resolution::Found { git, .. } => git,
        other => panic!("no Git: {other:?}"),
    }
}

fn agent() -> Resolution {
    Resolution {
        who: Who {
            actor: Actor::Agent {
                kind: AgentKind::ClaudeCode,
                name: None,
                origin: AgentOrigin::Detected,
            },
            requester: Requester::Agent {
                name: "claude".into(),
                origin: RequesterOrigin::Detected,
                session_id: "session-1".into(),
            },
        },
        via: ResolvedVia::Ancestry,
        executor_operation: None,
        confirmable: false,
    }
}

const CALLER: Caller = Caller {
    connection: 7,
    pid: 4_242,
    start_us: 1,
    mcp: true,
};

fn private_dir(path: &Path) {
    std::fs::create_dir_all(path).expect("dir");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// Clears the hook even when the test panics, so no other step of this thread sees it.
struct HookGuard;

impl Drop for HookGuard {
    fn drop(&mut self) {
        BEFORE_MKDIR.with(|hook| *hook.borrow_mut() = None);
    }
}

#[test]
fn an_ancestor_swapped_for_a_link_before_mkdir_fails_the_step_and_touches_nothing() {
    let fx = Fixture::with_commit(&gitraptor_testkit::fixture::git_from_path());
    std::fs::set_permissions(&fx.root, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let nest = fx.root.join("nest");
    private_dir(&nest);
    let decoy = fx.root.join("decoy");
    private_dir(&decoy);
    std::fs::write(decoy.join("keep.txt"), "mine\n").expect("decoy content");

    let profile = tempfile::tempdir().expect("profile dir");
    let dirs = ProfileDirs::under_root(profile.path().join("profile"));
    let (oplog, _) = Oplog::open(&dirs, REPO, 1).expect("oplog");
    let common = fx.repo.join(".git").canonicalize().expect("common dir");
    let repos = Arc::new(TmRepos::new(dirs.clone()));
    repos.insert(REPO, &common, oplog);
    let mut wiring = OperationsWiring::production_from(&|_| None).with_commit_env(CommitEnv {
        git: system_git(),
        home: Some(fx.home.clone()),
    });
    let gate: Arc<dyn GuardrailsGate> = Arc::clone(&wiring.gate);
    gate.attach(
        &Arc::new(GuardRegistry::for_profile(dirs)),
        Arc::new(|_entry| true),
    );
    wiring.catalog.attach_site(Arc::new(FixedSite(Site {
        base: Some(RefName::new("main").expect("ref name")),
        template: PathTemplate::parse("<padre>/nest/<repo>-<rama>").ok(),
        protected: vec![profile.path().to_path_buf(), common.clone()],
        main_root: Some(fx.repo.canonicalize().expect("repo root")),
        home: Some(fx.home.clone()),
        agent_repo_limit: 32,
        log: None,
    })));
    wiring.prior_deadline = Duration::from_secs(10);
    let backend = DaemonBackend::new(repos, wiring, Arc::new(McpRepos::new([REPO.to_owned()])));
    let executor = Executor::new(gate);

    let mut args = Map::new();
    args.insert("branch".into(), json!("feat/pagos"));
    let repo = backend.repo_of(&fx.repo).expect("the repo is observed");
    let resolution = agent();
    let plan = executor
        .prepare(
            &backend,
            PrepareInput {
                caller: CALLER,
                resolution: &resolution,
                layer: Layer::Mcp,
                channel: RequestChannel::Mcp,
                params: &PrepareParams {
                    operation: OperationId::CreateWorktree,
                    worktree: None,
                    args,
                    surface: None,
                    session_env: Vec::new(),
                },
                repo,
                confirm_refusal: None,
            },
        )
        .unwrap_or_else(|e| panic!("prepare feat/pagos: {e:?}"))
        .plan_id;

    // In the window: `nest` becomes a link to the decoy, after the step's own path check.
    let real = fx.root.join("nest-real");
    let (hook_nest, hook_real, hook_decoy) = (nest.clone(), real.clone(), decoy.clone());
    let _guard = HookGuard;
    BEFORE_MKDIR.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |_path: &Path| {
            std::fs::rename(&hook_nest, &hook_real).expect("move the ancestor away");
            std::os::unix::fs::symlink(&hook_decoy, &hook_nest).expect("link in its place");
        }));
    });

    let marks = Arc::new(ExecutorMarks::default());
    let stopping = AtomicBool::new(false);
    let again = || Ok((agent(), Layer::Mcp, None));
    let capture = |ask: &ManualAsk| {
        Ok::<_, ManualError>(ManualCaptured {
            snapshot_id: "00000000-0000-4000-8000-000000000001".into(),
            worktree: ask.worktree.clone(),
        })
    };
    let engine_mark = |_repo: &str, _worktrees: &[PathBuf]| Some(1);
    let after_step = |_repo: &str, _worktrees: &[PathBuf], _operation: &str| {};
    let publish = |_kind: &str, _data| {};
    let env = RunEnv {
        marks: &marks,
        procs: &SystemProcs,
        stopping: &stopping,
        prior_deadline: Duration::from_secs(10),
        engine_mark: &engine_mark,
        engine: None,
        after_step: &after_step,
        publish: &publish,
        capture: &capture,
    };
    let result = executor.run_any(
        &backend,
        RunInput {
            caller: CALLER,
            resolution: &resolution,
            params: &RunParams {
                plan_id: plan,
                accepted_warnings: Vec::new(),
                confirmation: None,
            },
            resolve_again: &again,
            rescope: &|_repo: &RepoHandle| Ok(()),
        },
        &env,
    );

    assert!(
        std::fs::symlink_metadata(&nest).is_ok_and(|m| m.file_type().is_symlink()),
        "the hook ran: the ancestor is a link now"
    );
    assert!(
        matches!(result, Err(ExecError::Protected(_))),
        "the step must fail its check of the whole path, got {:?}",
        result.as_ref().map(|d| match d {
            RunDone::Protected(done) => format!("{:?}", done.result),
            other => format!("{other:?}"),
        })
    );
    let listed = fx.git(&["worktree", "list", "--porcelain"]);
    assert_eq!(
        listed
            .lines()
            .filter(|l| l.starts_with("worktree "))
            .count(),
        1,
        "no worktree was registered: {listed}"
    );
    let branch = fx
        .git_command(
            &fx.repo,
            &["rev-parse", "--verify", "-q", "refs/heads/feat/pagos"],
        )
        .output()
        .expect("git runs");
    assert!(!branch.status.success(), "no branch was created");
    assert_eq!(
        std::fs::read_to_string(decoy.join("keep.txt")).expect("decoy content"),
        "mine\n",
        "the link's target keeps its content"
    );
    assert!(
        std::fs::symlink_metadata(decoy.join("repo-feat-pagos")).is_err(),
        "the empty folder the step made behind the link is gone, and nothing else"
    );
    assert!(
        std::fs::read_dir(&real)
            .expect("real ancestor")
            .next()
            .is_none(),
        "nothing was created in the real ancestor"
    );
}
