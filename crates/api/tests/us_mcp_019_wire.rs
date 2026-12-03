//! US-MCP-019 T001: the `create-worktree` contract of `crates/api`: the reasons and tool codes
//! that travel on the wire, the cockpit-only arguments, the view, the branch rule for an agent,
//! the path template and the `created` field of the run result.

// The path-template tests are Unix-only until G1: their helpers and imports go unused elsewhere.
#![cfg_attr(not(unix), allow(unused_imports, dead_code))]

use std::path::{Path, PathBuf};

use gitraptor_api::capability;
use gitraptor_api::catalog::{
    COCKPIT_ONLY_CREATE_ARGS, CreateWorktreeArgs, OperationArgs, OperationId, OperationOutcome,
    RejectReason, check_agent_branch, describe, worktree_path_from_template,
};
use gitraptor_api::mcp_view::{McpCreateWorktreeView, McpToolError};
use gitraptor_api::timemachine::{OperationRunResult, RequestChannel, RequesterView, ResolvedVia};
use gitraptor_api::worktree_template::{PathTemplate, TemplateError, TemplateInput};
use gitraptor_api::{Actor, catalog::Layer};
use serde_json::{Map, Value, json};

/// The seven reasons of the channel this story adds, as the daemon writes them.
const NEW_REASONS: [&str; 7] = [
    "branch-exists",
    "new-path-exists",
    "base-unconfirmed",
    "base-missing",
    "invalid-branch",
    "no-free-space",
    "repo-worktree-limit",
];

/// The eight codes of the tool this story adds.
const NEW_CODES: [&str; 8] = [
    "invalid-branch",
    "branch-exists",
    "path-exists",
    "invalid-location",
    "base-unconfirmed",
    "base-missing",
    "no-free-space",
    "repo-worktree-limit",
];

fn args_of(value: Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

#[test]
fn the_seven_new_reject_reasons_travel_with_their_wire_name() {
    for name in NEW_REASONS {
        let parsed = serde_json::from_value::<RejectReason>(json!(name));
        let reason = parsed.unwrap_or_else(|e| {
            panic!("RejectReason has no variant with the wire name `{name}`: {e}")
        });
        assert_eq!(
            serde_json::to_value(reason).expect("serializes"),
            json!(name),
            "`{name}` must round-trip"
        );
    }
}

#[test]
fn only_an_existing_path_is_new_path_exists() {
    // The core maps `NewPathError::Exists` alone to `new-path-exists` (create_worktree_tests);
    // here, the wire keeps the two reasons apart: "choose another name" is not "the location
    // does not serve".
    let exists = serde_json::from_value::<RejectReason>(json!("new-path-exists"))
        .expect("RejectReason::NewPathExists exists on the wire");
    let refused = serde_json::from_value::<RejectReason>(json!("new-path-refused"))
        .expect("RejectReason::NewPathRefused exists");
    assert_ne!(exists, refused, "the two reasons are different variants");
}

#[test]
fn the_eight_new_tool_codes_are_in_all_with_their_wire_name() {
    assert_eq!(
        McpToolError::ALL.len(),
        42,
        "McpToolError::ALL goes from 34 to 42 codes"
    );
    for name in NEW_CODES {
        let code = serde_json::from_value::<McpToolError>(json!(name))
            .unwrap_or_else(|e| panic!("McpToolError has no code `{name}`: {e}"));
        assert_eq!(code.as_str(), name, "`as_str` of `{name}`");
        assert!(
            McpToolError::ALL.contains(&code),
            "`{name}` is missing from McpToolError::ALL"
        );
    }
}

#[test]
fn create_worktree_args_take_the_cockpit_flags_and_keep_their_shape() {
    // Without the flags the arguments are what they were.
    let plain = serde_json::from_value::<CreateWorktreeArgs>(json!({"branch": "feat/x"}))
        .expect("a plain create-worktree parses");
    assert_eq!(
        serde_json::to_value(&plain).expect("serializes")["branch"],
        "feat/x"
    );
    // With them, `reuse_branch` and `seed_copy` are accepted and default to false.
    for flag in ["reuse_branch", "seed_copy"] {
        let args = json!({"branch": "feat/x", flag: true});
        assert!(
            serde_json::from_value::<CreateWorktreeArgs>(args.clone()).is_ok(),
            "CreateWorktreeArgs must accept `{flag}`"
        );
        let parsed =
            OperationArgs::parse(OperationId::CreateWorktree, &args_of(args.clone()), false);
        assert!(
            parsed.is_ok(),
            "a full connection may send `{flag}`: {parsed:?}"
        );
        // The narrow MCP schema is the third fence: it still refuses them.
        assert!(
            OperationArgs::parse(OperationId::CreateWorktree, &args_of(args), true).is_err(),
            "the MCP schema must refuse `{flag}`"
        );
        // What enters the fingerprint carries the flag only when it is true.
        let with = OperationArgs::parse(
            OperationId::CreateWorktree,
            &args_of(json!({"branch": "feat/x", flag: true})),
            false,
        )
        .expect("parses");
        assert_eq!(
            with.fingerprint_view()[flag],
            json!(true),
            "the fingerprint must carry `{flag}` when it is true"
        );
    }
    let default = OperationArgs::parse(
        OperationId::CreateWorktree,
        &args_of(json!({"branch": "feat/x", "reuse_branch": false, "seed_copy": false})),
        false,
    )
    .expect("false flags parse");
    let view = default.fingerprint_view();
    assert!(
        view.get("reuse_branch").is_none() && view.get("seed_copy").is_none(),
        "false flags stay out of the fingerprint: {view}"
    );
}

#[test]
fn the_mcp_schema_has_only_branch() {
    let schema_of = |mcp: bool| {
        describe(mcp)
            .operations
            .into_iter()
            .find(|o| o.id == OperationId::CreateWorktree)
            .expect("create-worktree is described")
            .args_schema
    };
    let keys = |schema: &Value| -> Vec<String> {
        let mut keys: Vec<String> = schema["properties"]
            .as_object()
            .map(|p| p.keys().cloned().collect())
            .unwrap_or_default();
        keys.sort();
        keys
    };
    assert_eq!(keys(&schema_of(true)), ["branch"], "the MCP schema");
    let full = keys(&schema_of(false));
    for key in ["branch", "path", "reuse_branch", "seed_copy"] {
        assert!(
            full.iter().any(|k| k == key),
            "the full schema must have `{key}`: {full:?}"
        );
    }
    assert_eq!(
        COCKPIT_ONLY_CREATE_ARGS,
        ["path", "reuse_branch", "seed_copy"],
        "the keys only the cockpit layer may send"
    );
}

#[test]
fn the_create_worktree_view_has_its_fixed_shape() {
    let full = json!({
        "path": {"untrusted": "/code/shop-feat-pagos"},
        "branch": {"untrusted": "feat/pagos"},
        "session_worktree": {"untrusted": "shop-feat-a"},
        "operation_id": "op_1",
        "next": "This session stays in its worktree; to work in the new one, open an agent session in that folder.",
    });
    let view = serde_json::from_value::<McpCreateWorktreeView>(full.clone())
        .expect("the view has path, branch, session_worktree, operation_id and next");
    assert_eq!(serde_json::to_value(&view).expect("serializes"), full);
    let mut extra = full;
    extra["extra"] = json!(1);
    assert!(
        serde_json::from_value::<McpCreateWorktreeView>(extra).is_err(),
        "the view denies unknown fields"
    );
}

#[test]
fn the_run_result_names_the_create_worktree_capability() {
    assert!(
        capability::all().any(|c| c.name == "operation.create-worktree"),
        "CAP_OPERATION_CREATE_WORKTREE is in the operation group"
    );
}

fn run_result_json() -> Value {
    let requester = RequesterView {
        actor: Actor::Unattributed,
        channel: RequestChannel::Mcp,
        via: ResolvedVia::Ancestry,
        confirmable: false,
    };
    json!({
        "operation_id": "op_1",
        "prior_snapshot_id": "snap_1",
        "fast_path": false,
        "requester": serde_json::to_value(requester).expect("requester"),
        "changed_refs": [{"untrusted": "refs/heads/feat/x"}],
        "outcome": serde_json::to_value(OperationOutcome::Done).expect("outcome"),
        "layer": serde_json::to_value(Layer::Mcp).expect("layer"),
        "git_output": null,
    })
}

#[test]
fn created_is_not_serialized_without_a_value() {
    let base = run_result_json();
    let plain: OperationRunResult =
        serde_json::from_value(base.clone()).expect("the former shape still parses");
    assert!(
        serde_json::to_value(&plain)
            .expect("serializes")
            .get("created")
            .is_none(),
        "a result without `created` must not carry the key (older clients deny unknown fields)"
    );

    let mut with = base;
    with["created"] = json!({
        "path": {"untrusted": "/code/shop-feat-pagos"},
        "branch": {"untrusted": "feat/pagos"},
    });
    let result: OperationRunResult = serde_json::from_value(with.clone())
        .expect("OperationRunResult has `created { path, branch }`");
    let back = serde_json::to_value(&result).expect("serializes");
    assert_eq!(back["created"], with["created"], "created travels as given");
    assert_eq!(
        serde_json::to_value(result.for_mcp()).expect("serializes")["created"],
        with["created"],
        "`for_mcp` keeps `created`"
    );
}

fn expand(text: &str, input: &TemplateInput<'_>) -> Result<PathBuf, TemplateError> {
    PathTemplate::parse(text).and_then(|t| t.render(input))
}

fn input<'a>(home: Option<&'a Path>, branch: &'a str) -> TemplateInput<'a> {
    TemplateInput {
        home,
        parent: Path::new("/code"),
        repo: "shop",
        branch,
    }
}

// Unix-style absolute fixtures: on Windows a path without a drive is not absolute. Portable
// fixtures wait for the cross-platform stage (G1, with I-04 of the security review); until then
// create-worktree is refused outside Unix. Gated with the coordinator's approval (2026-12-03).
#[cfg(unix)]
#[test]
fn a_template_expands_its_closed_markers() {
    let home = Path::new("/home/u");
    assert_eq!(
        expand(
            "~/orca/workspaces/<repo>/<rama>",
            &input(Some(home), "feat-pagos")
        ),
        Ok(PathBuf::from("/home/u/orca/workspaces/shop/feat-pagos")),
        "`~/`, `<repo>` and `<rama>` expand"
    );
    assert_eq!(
        expand("<padre>/<repo>-<rama>", &input(None, "feat-pagos")),
        Ok(PathBuf::from("/code/shop-feat-pagos")),
        "`<padre>` expands"
    );
    // The default, with no template at all: `<padre>/<repo>-<rama>`.
    assert_eq!(
        worktree_path_from_template(None, &input(None, "feat-pagos")).ok(),
        Some(PathBuf::from("/code/shop-feat-pagos")),
        "no template means <padre>/<repo>-<rama>"
    );
    let template = PathTemplate::parse("~/w/<rama>").expect("a template parses");
    assert_eq!(
        worktree_path_from_template(Some(&template), &input(Some(home), "b")).ok(),
        Some(PathBuf::from("/home/u/w/b")),
        "worktree_path_from_template renders the template"
    );
}

// Unix-style absolute fixtures: on Windows a path without a drive is not absolute. Portable
// fixtures wait for the cross-platform stage (G1, with I-04 of the security review); until then
// create-worktree is refused outside Unix. Gated with the coordinator's approval (2026-12-03).
#[cfg(unix)]
#[test]
fn a_template_never_expands_more_than_its_markers() {
    let home = Path::new("/home/u");
    let at = |branch: &str| expand("<padre>/<rama>", &input(Some(home), branch));
    // Nothing else is a marker: no variables, no `~user`, no wildcards, no `..`, no braces.
    for text in [
        "$HOME/<rama>",
        "${HOME}/<rama>",
        "%USERPROFILE%/<rama>",
        "~root/<rama>",
        "/code/*/<rama>",
        "/code/../<rama>",
        "/code/<unknown>/<rama>",
        "/code/<REPO>/<rama>",
    ] {
        assert!(
            PathTemplate::parse(text)
                .and_then(|t| t.render(&input(Some(home), "feat-x")))
                .is_err(),
            "`{text}` must not expand"
        );
    }
    // A value that looks like a marker or a variable is data: it is never expanded twice.
    for branch in ["$HOME", "<padre>", "~root", "%USERPROFILE%"] {
        let rendered = at(branch).unwrap_or_else(|e| panic!("`{branch}` renders: {e:?}"));
        assert_eq!(
            rendered,
            Path::new("/code").join(branch),
            "`{branch}` stays literal"
        );
    }
    // The result is absolute, with no UNC, and each component is 1 to 255 bytes.
    assert_eq!(
        expand("orca/<rama>", &input(Some(home), "b")),
        Err(TemplateError::NotAbsolute)
    );
    for unc in ["//server/share/<rama>", r"\\server\share\<rama>"] {
        assert_eq!(
            expand(unc, &input(Some(home), "b")),
            Err(TemplateError::Unc),
            "{unc}"
        );
    }
    assert_eq!(
        expand("~/<rama>", &input(None, "b")),
        Err(TemplateError::NoHome),
        "`~/` with no home"
    );
    assert!(at(&"a".repeat(255)).is_ok(), "255 bytes is the limit");
    assert_eq!(
        at(&"a".repeat(256)),
        Err(TemplateError::BadComponent),
        "256 bytes is over it"
    );
    assert_eq!(
        at(&"é".repeat(128)),
        Err(TemplateError::BadComponent),
        "the limit counts bytes (256)"
    );
    // The last component is never a Windows device name, on any platform.
    for device in [
        "CON", "con", "PRN", "AUX", "NUL", "nul.txt", "COM1", "com9", "LPT1", "lpt9.log",
    ] {
        assert_eq!(
            at(device),
            Err(TemplateError::ReservedName),
            "`{device}` is a device name"
        );
    }
    assert!(at("COM0").is_ok() && at("console").is_ok(), "not devices");
}

#[test]
fn agent_branches_are_limited_to_a_safe_charset() {
    for ok in [
        "feat/pagos",
        "Feat/Pagos_1.2-x",
        "gitraptorx",
        "feat/gitraptor",
        "gitraptor-x",
        "release-1.0",
    ] {
        assert!(
            check_agent_branch(ok).is_ok(),
            "`{ok}` is a valid agent branch"
        );
    }
    // The reserved namespace, exact or as a folder prefix, with ASCII case folded.
    for reserved in [
        "gitraptor",
        "gitraptor/seed",
        "GitRaptor/x",
        "GITRAPTOR/a/b",
    ] {
        let err = check_agent_branch(reserved)
            .expect_err(&format!("`{reserved}` is in the reserved namespace"));
        assert_eq!(err.field, "branch");
    }
    // Anything outside [A-Za-z0-9._/-].
    for bad in [
        "feat/pagós",
        "feat/a b",
        "feat/é",
        "a\u{202e}b",
        "a~b",
        "a@b",
        "a+b",
        "a:b",
        "日本語",
    ] {
        assert!(
            check_agent_branch(bad).is_err(),
            "`{bad:?}` has a character outside the safe set"
        );
    }
}
