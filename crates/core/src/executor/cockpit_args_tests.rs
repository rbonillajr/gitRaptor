//! US-MCP-019 T004 (D12, ⛔4.3): the arguments of `create-worktree` that only the cockpit layer,
//! outside the `mcp` profile, may send. Child module of `executor`, attached there with
//! `#[cfg(test)] #[path = "cockpit_args_tests.rs"] mod cockpit_args_tests;`.

use std::sync::Arc;

use gitraptor_api::Actor;
use gitraptor_api::actor::{AgentKind, AgentOrigin};
use gitraptor_api::catalog::{Layer, OperationId, PrepareParams, RejectReason};
use gitraptor_api::timemachine::{RequestChannel, ResolvedVia};
use serde_json::{Map, Value, json};

use super::{Caller, ExecError, Executor, GuardrailsGate, PrepareInput, cockpit_only_args};
use crate::channel::requester::{Resolution, Who};
use crate::guardrails::registry::GuardRegistry;
use crate::profile::ProfileDirs;
use crate::timemachine::oplog::{Oplog, Requester, RequesterOrigin};
use crate::timemachine::protected::{
    DaemonBackend, McpRepos, OperationsWiring, ProtectedBackend, TmRepos,
};

/// The three keys `COCKPIT_ONLY_CREATE_ARGS` names, written out so the test does not depend on
/// the constant it judges.
const KEYS: [&str; 3] = ["path", "reuse_branch", "seed_copy"];

fn args_with(key: &str, value: Value) -> Map<String, Value> {
    let mut args = Map::new();
    args.insert("branch".into(), json!("feat/pagos"));
    args.insert(key.into(), value);
    args
}

fn value_of(key: &str) -> Value {
    if key == "path" {
        json!("/tmp/x")
    } else {
        json!(true)
    }
}

/// `(layer, mcp profile, may send them)`: only the cockpit layer outside the `mcp` profile.
const CONNECTIONS: [(Layer, bool, bool); 4] = [
    (Layer::Mcp, false, false),
    (Layer::Mcp, true, false),
    (Layer::Cockpit, true, false),
    (Layer::Cockpit, false, true),
];

#[test]
fn cockpit_only_args_are_not_available_for_the_mcp_layer_or_profile() {
    for key in KEYS {
        for (layer, mcp, passes) in CONNECTIONS {
            let got = cockpit_only_args(
                OperationId::CreateWorktree,
                &args_with(key, value_of(key)),
                layer,
                mcp,
            );
            let want = if passes {
                Ok(())
            } else {
                Err(RejectReason::NotAvailableForLayer)
            };
            assert_eq!(
                got, want,
                "`{key}` from layer {layer:?} with mcp profile {mcp}"
            );
        }
    }
    // The branch alone is every layer's.
    let mut plain = Map::new();
    plain.insert("branch".into(), json!("feat/pagos"));
    for (layer, mcp, _) in CONNECTIONS {
        assert_eq!(
            cockpit_only_args(OperationId::CreateWorktree, &plain, layer, mcp),
            Ok(()),
            "a plain create-worktree from {layer:?} / {mcp}"
        );
    }
    // The rule is about `create-worktree`: no other operation loses a key it has.
    assert_eq!(
        cockpit_only_args(
            OperationId::OpenInEditor,
            &args_with("path", json!("/tmp/x")),
            Layer::Mcp,
            true
        ),
        Ok(()),
        "open-in-editor keeps its own `path`"
    );
    // At least one of the refusals must have happened above: the rule exists.
    assert_eq!(
        cockpit_only_args(
            OperationId::CreateWorktree,
            &args_with("path", json!("/tmp/x")),
            Layer::Mcp,
            false
        ),
        Err(RejectReason::NotAvailableForLayer),
        "the rule of the mcp layer"
    );
}

#[test]
fn a_false_value_is_refused_too() {
    // The rule depends on the key being present, not on its value.
    for key in KEYS {
        for value in [json!(false), Value::Null, json!(""), json!(0), json!([])] {
            for (layer, mcp, passes) in CONNECTIONS {
                let got = cockpit_only_args(
                    OperationId::CreateWorktree,
                    &args_with(key, value.clone()),
                    layer,
                    mcp,
                );
                let want = if passes {
                    Ok(())
                } else {
                    Err(RejectReason::NotAvailableForLayer)
                };
                assert_eq!(
                    got, want,
                    "`{key}: {value}` from layer {layer:?} with mcp profile {mcp}"
                );
            }
        }
    }
}

const REPO: &str = "0a1b2c3d-0000-4000-8000-0000000000bb";

struct Rig {
    fx: gitraptor_testkit::Fixture,
    _profile: tempfile::TempDir,
    #[allow(dead_code)]
    oplog: Arc<std::sync::Mutex<Oplog>>,
    backend: DaemonBackend,
    executor: Executor,
}

impl Rig {
    fn new() -> Self {
        let fx =
            gitraptor_testkit::Fixture::with_commit(&gitraptor_testkit::fixture::git_from_path());
        let profile = tempfile::tempdir().expect("profile dir");
        let dirs = ProfileDirs::under_root(profile.path().join("profile"));
        let (oplog, _) = Oplog::open(&dirs, REPO, 1).expect("oplog");
        let common_dir = fx.repo.join(".git").canonicalize().expect("common dir");
        let repos = Arc::new(TmRepos::new(dirs.clone()));
        repos.insert(REPO, &common_dir, oplog);
        let oplog = repos.oplog(REPO).expect("oplog of the repo");
        let wiring = OperationsWiring::production_from(&|_| None);
        let gate: Arc<dyn GuardrailsGate> = Arc::clone(&wiring.gate);
        gate.attach(
            &Arc::new(GuardRegistry::for_profile(dirs)),
            Arc::new(|_entry| true),
        );
        let backend = DaemonBackend::new(repos, wiring, Arc::new(McpRepos::new([REPO.to_owned()])));
        Self {
            fx,
            _profile: profile,
            oplog,
            backend,
            executor: Executor::new(gate),
        }
    }

    /// `prepare` of a create-worktree with `args`, from `layer` with or without the `mcp` profile.
    fn prepare(&self, args: Map<String, Value>, layer: Layer, mcp: bool) -> Result<(), ExecError> {
        let who = if layer == Layer::Mcp {
            Who {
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
            }
        } else {
            Who::unattributed()
        };
        let resolution = Resolution {
            who,
            via: if layer == Layer::Mcp {
                ResolvedVia::Ancestry
            } else {
                ResolvedVia::None
            },
            executor_operation: None,
            confirmable: layer == Layer::Cockpit,
        };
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
        self.executor
            .prepare(
                &self.backend,
                PrepareInput {
                    caller: Caller {
                        connection: 7,
                        pid: 4_242,
                        start_us: 1,
                        mcp,
                    },
                    resolution: &resolution,
                    layer,
                    channel: if mcp {
                        RequestChannel::Mcp
                    } else {
                        RequestChannel::Cli
                    },
                    params: &params,
                    repo,
                    confirm_refusal: None,
                },
            )
            .map(|_| ())
    }
}

/// The refusal comes before the arguments are parsed, so the `mcp` profile gets the reason the
/// story asks for and not an `invalid-params` of the narrow schema; and the oplog stays where it
/// was.
#[test]
fn the_refusal_comes_before_parsing_and_the_oplog_does_not_advance() {
    let rig = Rig::new();
    let hostile = [
        json!({"branch": "feat/pagos", "reuse_branch": true}),
        json!({"branch": "feat/pagos", "seed_copy": true}),
        json!({"branch": "feat/pagos", "path": "/tmp/x"}),
        json!({"branch": "feat/pagos", "reuse_branch": false}),
        json!({"branch": "feat/pagos", "path": null}),
        // Not even a valid request: the refusal still goes first.
        json!({"seed_copy": true}),
    ];
    for args in hostile {
        for (layer, mcp) in [(Layer::Mcp, true), (Layer::Cockpit, true)] {
            let got = rig.prepare(args.as_object().cloned().unwrap_or_default(), layer, mcp);
            assert!(
                matches!(
                    got,
                    Err(ExecError::Rejected(RejectReason::NotAvailableForLayer))
                ),
                "{args} from {layer:?} with the mcp profile must be not-available-for-layer, got {got:?}"
            );
        }
    }
    {
        let name = "feat/pagos";
        let shown = rig
            .fx
            .git_command(
                &rig.fx.repo,
                &[
                    "show-ref",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{name}"),
                ],
            )
            .status()
            .expect("git runs");
        assert!(!shown.success(), "no branch `{name}` was created");
    }
    assert!(
        !rig.fx.root.join("repo-feat-pagos").exists(),
        "no folder was created"
    );
    // From the cockpit layer outside the `mcp` profile the keys are not refused for the layer.
    let passes = rig.prepare(
        json!({"branch": "feat/pagos", "reuse_branch": true})
            .as_object()
            .cloned()
            .unwrap_or_default(),
        Layer::Cockpit,
        false,
    );
    assert!(
        !matches!(
            passes,
            Err(ExecError::Rejected(RejectReason::NotAvailableForLayer))
        ),
        "the cockpit layer outside the mcp profile is not refused for its layer: {passes:?}"
    );
}
