//! The `create_worktree` tool (DS-US-MCP-019 T006): a new branch from the confirmed base with
//! its worktree in the developer's default folder, and no path to choose. Signature stub: the
//! functions answer harmlessly wrong until the tool is built; its tests are in
//! `create_worktree_tests.rs`.
#![allow(dead_code)]

use std::sync::Arc;

use gitraptor_api::mcp_view::{McpCreateWorktreeView, McpToolError};
use gitraptor_api::timemachine::OperationRunResult;
use rmcp::model::{JsonObject, Tool};
use serde_json::Value;

use crate::engine::Engine;
use crate::messages::{Lang, ToolRefusal};

pub const CREATE_WORKTREE_TOOL: &str = "create_worktree";

/// Constant, in English (RES-MCP-01: at most 150 tokens with its input schema).
pub(crate) const CREATE_WORKTREE_DESCRIPTION: &str = "";

pub fn tool() -> Tool {
    Tool::new(
        CREATE_WORKTREE_TOOL,
        CREATE_WORKTREE_DESCRIPTION,
        JsonObject::new(),
    )
    .with_raw_output_schema(crate::server::output_schema::<McpCreateWorktreeView>())
}

/// The `branch` of a call, or the name of the field that makes it malformed.
pub fn branch_argument(_arguments: Option<&JsonObject>) -> Result<&str, &str> {
    Ok("")
}

/// A branch the daemon would refuse is refused here, without calling it.
pub fn check_branch(_branch: &str) -> Result<(), ToolRefusal> {
    Ok(())
}

/// What the tool gives: `path`, `branch`, `session_worktree`, `operation_id` and `next`.
pub fn view(
    _run: &OperationRunResult,
    _session_worktree: &str,
    _lang: Lang,
) -> Result<Value, ToolRefusal> {
    Err(McpToolError::Internal.into())
}

/// Validates, then prepares and runs on the engine.
pub async fn call(
    _engine: &Arc<Engine>,
    _branch: &str,
    _session_worktree: &str,
    _lang: Lang,
) -> Result<Value, ToolRefusal> {
    Err(McpToolError::Internal.into())
}

#[cfg(test)]
#[path = "create_worktree_tests.rs"]
mod create_worktree_tests;
