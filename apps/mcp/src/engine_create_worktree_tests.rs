//! How the reasons the daemon rejects a `create-worktree` plan with become tool codes, and when
//! a failed call is `outcome-unknown` (DS-US-MCP-019 T006 step 5 and 6, D9). Dedicated file
//! (wired from `engine.rs` by one line): the criteria's tests must not live in the production
//! file.
//!
//! The table of rejections is the one every write tool shares (`rejected_refusal`), which
//! `commit_refusal` and `snapshot_refusal` reach: both are asked, so the rows hold whichever
//! write tool is the caller.

use std::sync::atomic::Ordering;

use gitraptor_api::catalog::OperationId;
use gitraptor_api::mcp_view::McpToolError;
use gitraptor_api::rpc::{ErrorObject, code};
use gitraptor_core::client::ClientError;
use serde_json::{Map, Value, json};

use super::{Engine, commit_refusal, snapshot_refusal};
use crate::messages::ToolRefusal;

fn rejected(reason: &str) -> ClientError {
    ClientError::Rpc(
        ErrorObject::new(code::OPERATION_REJECTED, "operation rejected")
            .with_data(json!({"reason": reason})),
    )
}

/// `(reason of the daemon, code of the tool)`.
const ROWS: [(&str, &str); 8] = [
    ("branch-exists", "branch-exists"),
    ("new-path-exists", "path-exists"),
    ("new-path-refused", "invalid-location"),
    ("base-unconfirmed", "base-unconfirmed"),
    ("base-missing", "base-missing"),
    ("invalid-branch", "invalid-branch"),
    ("no-free-space", "no-free-space"),
    ("repo-worktree-limit", "repo-worktree-limit"),
];

#[test]
fn the_daemons_rejections_map_to_the_tools_codes_without_params() {
    for (reason, expected) in ROWS {
        for (who, refused) in [
            ("commit_refusal", commit_refusal(&rejected(reason))),
            ("snapshot_refusal", snapshot_refusal(&rejected(reason))),
        ] {
            assert_eq!(
                refused.code.as_str(),
                expected,
                "{who}: the reason `{reason}` must be the code `{expected}`"
            );
            assert!(
                refused.params.is_none(),
                "{who}: `{expected}` carries no params (D5): {:?}",
                refused.params
            );
        }
    }
}

/// The rows that were there keep their codes.
#[test]
fn the_rows_that_were_there_do_not_change() {
    for (reason, expected) in [
        ("state-changed", "state-changed"),
        ("unattributed-without-cockpit", "unattributed"),
        ("git-busy", "git-busy"),
        ("guardrails-confirmation-required", "confirmation-required"),
        ("something-a-newer-daemon-says", "internal"),
    ] {
        assert_eq!(
            commit_refusal(&rejected(reason)).code.as_str(),
            expected,
            "`{reason}`"
        );
    }
}

fn args() -> Map<String, Value> {
    Map::from_iter([("branch".to_owned(), json!("feat/pagos"))])
}

/// `outcome-unknown` only after `run` was sent: a call that ends before it (the connection is
/// held by another call) is told as a late call, never as an unknown outcome, and it does not
/// mark `run` as sent.
#[test]
fn outcome_unknown_only_happens_after_run_was_sent() {
    let engine = Engine::default();
    // Never connected: the engine is unavailable, nothing was sent.
    let held = engine.client.lock().unwrap();
    let refused = engine
        .prepare_and_run(OperationId::CreateWorktree, args())
        .expect_err("a held connection answers at once");
    assert_eq!(
        refused,
        ToolRefusal::from(McpToolError::EngineUnavailable),
        "no connection yet: the engine counts as unavailable"
    );
    assert!(!engine.run_sent.load(Ordering::Relaxed), "run was not sent");
    assert_eq!(
        engine.late_write(),
        McpToolError::EngineUnavailable,
        "before `run`, a late call is never `outcome-unknown`"
    );
    drop(held);

    // Connected, and the connection held by a call that has not ended: it was late.
    engine.connected.store(true, Ordering::Relaxed);
    let held = engine.client.lock().unwrap();
    let refused = engine
        .prepare_and_run(OperationId::CreateWorktree, args())
        .expect_err("a held connection answers at once");
    assert_eq!(refused, ToolRefusal::from(McpToolError::TimeLimit));
    assert!(!engine.run_sent.load(Ordering::Relaxed), "run was not sent");
    assert_ne!(engine.late_write(), McpToolError::OutcomeUnknown);
    drop(held);

    // Once `run` is sent, nobody knows whether the worktree was created.
    engine.run_sent.store(true, Ordering::Relaxed);
    assert_eq!(engine.late_write(), McpToolError::OutcomeUnknown);
}
