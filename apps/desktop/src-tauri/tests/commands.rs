//! IPC1 (TS-DSK-001 T002, ADR-GRP-017 § 1): the envelope `{"params": {…}}` rejects unknown fields at
//! both levels, `app_info` answers the crate version and the protocol version, and the
//! `#[tauri::command]` functions of `src/commands` are exactly the list of `commands.json`.
//!
//! Assumed public items (Dev Spec § Firmas + critic round 1): `ipc::parse`, `ipc::CommandError`
//! (Serialize), `commands::app_info::{info, AppInfo}` (`info()` is the pure fn the command delegates to).

use gitraptor_desktop::commands::app_info;
use gitraptor_desktop::commands::engine_retry::EngineRetryParams;
use gitraptor_desktop::commands::engine_watch::EngineWatchParams;
use gitraptor_desktop::commands::fleet_open::FleetOpenParams;
use gitraptor_desktop::commands::guard_blocks::GuardBlocksParams;
use gitraptor_desktop::commands::repo_pick::RepoPickParams;
use gitraptor_desktop::commands::write::repo_add::RepoAddParams;
use gitraptor_desktop::engine::link::{ConnectFailure, Connector, Link};
use gitraptor_desktop::engine::write_gate::{
    DAEMON_METHODS, RESERVED_DAEMON_METHODS, WRITE_COMMANDS,
};
use gitraptor_desktop::engine::{EngineHub, NotWatching};
use gitraptor_desktop::ipc::{CommandError, from_body, parse};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use tauri::ipc::InvokeBody;

const ROOT: &str = env!("CARGO_MANIFEST_DIR");

/// The closed list after US-DSK-001 and TS-DSK-002, sorted as `commands_json` returns it.
const NINE_COMMANDS: [&str; 9] = [
    "app_info",
    "engine_autostart",
    "engine_autostart_offer",
    "engine_retry",
    "engine_watch",
    "fleet_open",
    "guard_blocks",
    "repo_add",
    "repo_pick",
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct EmptyParams {}

fn invalid_params(body: Value) {
    let got = parse::<EmptyParams>(&body);
    let err: CommandError = match got {
        Ok(_) => panic!("IPC1: {body} must be rejected with invalid-params"),
        Err(e) => e,
    };
    assert_eq!(
        serde_json::to_value(&err).unwrap(),
        json!({"code": "invalid-params"}),
        "IPC1: rejection of {body} must serialise to {{\"code\":\"invalid-params\"}}"
    );
}

#[test]
fn ipc1_empty_params_object_is_accepted() {
    assert!(
        parse::<EmptyParams>(&json!({"params": {}})).is_ok(),
        "IPC1: {{\"params\":{{}}}} must parse"
    );
}

#[test]
fn ipc1_unknown_field_inside_params_is_invalid_params() {
    invalid_params(json!({"params": {"x": 1}}));
}

#[test]
fn ipc1_unknown_field_outside_params_is_invalid_params() {
    invalid_params(json!({"params": {}, "extra": 1}));
}

#[test]
fn ipc1_missing_params_or_non_object_body_is_invalid_params() {
    invalid_params(json!({}));
    invalid_params(json!("x"));
    invalid_params(json!([]));
    invalid_params(Value::Null);
}

#[test]
fn ipc1_app_info_reports_crate_version_and_protocol() {
    let v = serde_json::to_value(app_info::info()).unwrap();
    assert_eq!(
        v,
        json!({
            "version": env!("CARGO_PKG_VERSION"),
            "protocol": gitraptor_api::PROTOCOL_VERSION,
        }),
        "IPC1: app_info must serialise camelCase {{version, protocol}} from CARGO_PKG_VERSION and PROTOCOL_VERSION"
    );
}

#[test]
fn ipc1_from_body_accepts_json_envelope_and_rejects_raw_bytes() {
    let ok = from_body::<EmptyParams>(&InvokeBody::Json(json!({"params": {}})));
    assert!(
        ok.is_ok(),
        "IPC1: InvokeBody::Json({{\"params\":{{}}}}) must parse"
    );
    let err: CommandError = match from_body::<EmptyParams>(&InvokeBody::Raw(vec![1, 2, 3])) {
        Ok(_) => panic!("IPC1: InvokeBody::Raw must be rejected"),
        Err(e) => e,
    };
    assert_eq!(
        serde_json::to_value(&err).unwrap(),
        json!({"code": "invalid-params"}),
        "IPC1: a raw body must serialise to invalid-params"
    );
}

fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let p = entry.unwrap().path();
        if p.is_dir() {
            out.extend(rust_files(&p));
        } else if p.extension().is_some_and(|e| e == "rs") {
            out.push(p);
        }
    }
    out
}

/// Names of the functions right after a `#[tauri::command]` attribute.
fn command_fns() -> Vec<String> {
    command_fns_in("src/commands")
}

/// The same, only in the files under `dir` (relative to the crate).
fn command_fns_in(dir: &str) -> Vec<String> {
    let mut names = Vec::new();
    for file in rust_files(&Path::new(ROOT).join(dir)) {
        let text = std::fs::read_to_string(&file)
            .unwrap()
            .replace("\r\n", "\n");
        let mut lines = text.lines();
        while let Some(line) = lines.next() {
            if line.trim() == "#[tauri::command]" {
                for next in lines.by_ref() {
                    let t = next.trim();
                    if let Some(rest) = t
                        .strip_prefix("pub async fn ")
                        .or_else(|| t.strip_prefix("pub fn "))
                        .or_else(|| t.strip_prefix("async fn "))
                        .or_else(|| t.strip_prefix("fn "))
                    {
                        names.push(rest.split(['(', '<']).next().unwrap().trim().to_string());
                        break;
                    }
                }
            }
        }
    }
    names.sort();
    names
}

fn commands_json() -> Vec<String> {
    let text = std::fs::read_to_string(Path::new(ROOT).join("commands.json"))
        .expect("IPC1: commands.json must exist");
    let mut v: Vec<String> = serde_json::from_str(&text).unwrap();
    v.sort();
    v
}

#[test]
fn ipc1_tauri_commands_match_commands_json() {
    let listed = commands_json();
    assert!(!listed.is_empty(), "IPC1: commands.json must not be empty");
    assert_eq!(
        command_fns(),
        listed,
        "IPC1: #[tauri::command] fns of src/commands must equal commands.json"
    );
}

#[test]
fn ipc1_capability_allows_each_command() {
    let text = std::fs::read_to_string(Path::new(ROOT).join("capabilities/main.json"))
        .expect("IPC1: capabilities/main.json must exist");
    let cap: Value = serde_json::from_str(&text).unwrap();
    let perms: Vec<&str> = cap["permissions"]
        .as_array()
        .expect("IPC1: capability has permissions")
        .iter()
        .map(|p| p.as_str().unwrap())
        .collect();
    for name in commands_json() {
        let permission = format!("allow-{}", name.replace('_', "-"));
        assert!(
            perms.contains(&permission.as_str()),
            "IPC1: capability main lacks {permission}"
        );
    }
}

// ---------------------------------------------------------------- D3-CMDS (DS-US-DSK-003 T005)

fn rejects<P: serde::de::DeserializeOwned>(body: Value) {
    let got = parse::<P>(&body);
    let err: CommandError = match got {
        Ok(_) => panic!("D3-CMDS: {body} must be rejected with invalid-params"),
        Err(e) => e,
    };
    assert_eq!(
        serde_json::to_value(&err).unwrap(),
        json!({"code": "invalid-params"}),
        "D3-CMDS: rejection of {body} must serialise to invalid-params"
    );
}

#[test]
fn d3_cmds_engine_commands_are_listed_and_allowed() {
    assert_eq!(
        commands_json(),
        NINE_COMMANDS,
        "D3-CMDS: commands.json is exactly the nine commands (app_info, engine_watch, engine_retry, fleet_open, guard_blocks, repo_pick, repo_add, engine_autostart, engine_autostart_offer)"
    );
    let text = std::fs::read_to_string(Path::new(ROOT).join("capabilities/main.json")).unwrap();
    let cap: Value = serde_json::from_str(&text).unwrap();
    let perms: Vec<&str> = cap["permissions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap())
        .collect();
    for permission in ["allow-engine-watch", "allow-engine-retry"] {
        assert!(
            perms.contains(&permission),
            "D3-CMDS: capability main lacks {permission}"
        );
    }
}

#[test]
fn d3_cmds_engine_watch_takes_a_channel_and_rejects_unknown_fields() {
    let channel = json!("__CHANNEL__:1");
    assert!(
        parse::<EngineWatchParams>(&json!({"params": {"channel": channel}})).is_ok(),
        "D3-CMDS: {{\"params\":{{\"channel\":\"__CHANNEL__:1\"}}}} must parse"
    );
    rejects::<EngineWatchParams>(json!({"params": {"channel": channel, "x": 1}}));
    rejects::<EngineWatchParams>(json!({"params": {"channel": channel}, "extra": 1}));
    rejects::<EngineWatchParams>(json!({"params": {}}));
}

struct NoEngine;

impl Connector for NoEngine {
    fn connect(&mut self, _start: bool) -> Result<Box<dyn Link>, ConnectFailure> {
        Err(ConnectFailure::NotRunning)
    }
}

#[test]
fn d3_cmds_engine_retry_needs_start_rejects_unknown_fields_and_is_not_watching_alone() {
    for start in [true, false] {
        let ok = parse::<EngineRetryParams>(&json!({"params": {"start": start}}));
        assert!(
            matches!(ok, Ok(ref p) if p.start == start),
            "D3-CMDS: {{\"params\":{{\"start\":{start}}}}} must parse"
        );
    }
    rejects::<EngineRetryParams>(json!({"params": {"start": true, "x": 1}}));
    rejects::<EngineRetryParams>(json!({"params": {"start": true}, "extra": 1}));
    rejects::<EngineRetryParams>(json!({"params": {}}));
    rejects::<EngineRetryParams>(json!({"params": {"start": "yes"}}));

    let hub = EngineHub::new(Box::new(NoEngine), None);
    assert_eq!(
        hub.retry(true),
        Err(NotWatching),
        "D3-CMDS: engine_retry without a supervisor is not-watching"
    );
    assert_eq!(
        serde_json::to_value(CommandError::NotWatching).unwrap(),
        json!({"code": "not-watching"}),
        "D3-CMDS: NotWatching serialises as not-watching"
    );
}

// ---------------------------------------------------------------- D4-CMD (DS-US-DSK-004 T002)

#[test]
fn fleet_open_is_in_the_closed_list_and_the_capability() {
    assert_eq!(
        commands_json(),
        NINE_COMMANDS,
        "D4-CMD: commands.json is exactly the nine commands (no relaxed contains)"
    );
    assert!(
        command_fns().iter().any(|c| c == "fleet_open"),
        "D4-CMD: src/commands has a #[tauri::command] fn fleet_open"
    );
    let text = std::fs::read_to_string(Path::new(ROOT).join("capabilities/main.json")).unwrap();
    let cap: Value = serde_json::from_str(&text).unwrap();
    let perms: Vec<&str> = cap["permissions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap())
        .collect();
    assert!(
        perms.contains(&"allow-fleet-open"),
        "D4-CMD: capability main lacks allow-fleet-open"
    );
}

/// What `fleet_open` decides about `body` before it reaches the supervisor: the envelope and the
/// id are checked either when the params are read or when the hub is asked to open, never later.
fn fleet_open_verdict(body: &Value) -> Result<(), CommandError> {
    let params = parse::<FleetOpenParams>(body)?;
    let hub = EngineHub::new(Box::new(NoEngine), None);
    hub.open(params.repo_id)
}

#[test]
fn fleet_open_accepts_params_and_rejects_bad_ids() {
    // A good id gets past the checks: with no supervisor the only thing left is not-watching.
    assert_eq!(
        fleet_open_verdict(&json!({"params": {"repoId": "tienda"}})),
        Err(CommandError::NotWatching),
        "D4-CMD: {{\"params\":{{\"repoId\":\"tienda\"}}}} must be accepted"
    );
    assert_eq!(
        fleet_open_verdict(&json!({"params": {"repoId": "a".repeat(128)}})),
        Err(CommandError::NotWatching),
        "D4-CMD: an id of exactly 128 bytes is accepted"
    );
    let invalid = [
        json!({"params": {"repoId": "tienda", "x": 1}}),
        json!({"params": {"repoId": "tienda"}, "extra": 1}),
        json!({"params": {}}),
        json!({"params": {"repoId": 7}}),
        json!({"params": {"repoId": ""}}),
        json!({"params": {"repoId": "a".repeat(129)}}),
        // 65 two-byte characters: 130 bytes, only 65 chars.
        json!({"params": {"repoId": "é".repeat(65)}}),
        json!({"params": {"repoId": "ti\u{0}enda"}}),
        json!({"params": {"repoId": "ti\nenda"}}),
        json!({"params": {"repoId": "ti\u{1b}]0;x\u{7}enda"}}),
        json!({"params": {"repoId": "ti\u{7f}enda"}}),
    ];
    for body in invalid {
        assert_eq!(
            fleet_open_verdict(&body),
            Err(CommandError::InvalidParams),
            "D4-CMD: {body} must be rejected with invalid-params"
        );
    }
}

#[test]
fn fleet_open_without_a_supervisor_is_not_watching() {
    assert!(
        command_fns().iter().any(|c| c == "fleet_open"),
        "D4-CMD: there is a #[tauri::command] fn fleet_open to answer not-watching"
    );
    let hub = EngineHub::new(Box::new(NoEngine), None);
    assert_eq!(
        hub.open("tienda".to_owned()),
        Err(CommandError::NotWatching),
        "D4-CMD: fleet_open without a supervisor is not-watching"
    );
    assert_eq!(
        serde_json::to_value(CommandError::NotWatching).unwrap(),
        json!({"code": "not-watching"}),
        "D4-CMD: NotWatching serialises as not-watching"
    );
}

/// D8-CMD (DS-US-DSK-008 D1, I-01): the predicted-conflict detail travels by the `Channel` the
/// supervisor already has, so no command name is about predictions, pairs or conflicts.
#[test]
fn the_prediction_detail_adds_no_ipc_command() {
    let about = |name: &String| {
        ["prediction", "pair", "conflict"]
            .iter()
            .any(|w| name.contains(w))
    };
    let listed: Vec<String> = commands_json().into_iter().filter(about).collect();
    assert!(
        listed.is_empty(),
        "D8-CMD: commands.json names a prediction command: {listed:?}"
    );
    let declared: Vec<String> = command_fns().into_iter().filter(about).collect();
    assert!(
        declared.is_empty(),
        "D8-CMD: a #[tauri::command] is about predictions: {declared:?}"
    );
}

/// D2-CMD (DS-US-DSK-005 D2): the graph travels by the `Channel` the supervisor already has, so no
/// command name is about the graph or its lanes. It does not pin the absolute list: the tests
/// above and below do.
#[test]
fn the_graph_adds_no_ipc_command() {
    let about = |name: &String| ["graph", "lane"].iter().any(|w| name.contains(w));
    let listed: Vec<String> = commands_json().into_iter().filter(about).collect();
    assert!(
        listed.is_empty(),
        "D2-CMD: commands.json names a graph command: {listed:?}"
    );
    let declared: Vec<String> = command_fns().into_iter().filter(about).collect();
    assert!(
        declared.is_empty(),
        "D2-CMD: a #[tauri::command] is about the graph: {declared:?}"
    );
}

// ---------------------------------------------------------------- D7-WIRE (DS-US-DSK-007 T002)

#[test]
fn guard_blocks_is_in_the_closed_list_and_the_capability() {
    assert_eq!(
        commands_json(),
        NINE_COMMANDS,
        "D7-WIRE: commands.json is exactly the nine commands, with guard_blocks (no relaxed 'contains')"
    );
    assert_eq!(
        command_fns(),
        commands_json(),
        "D7-WIRE: the #[tauri::command] fns of src/commands are exactly the list"
    );
    let text = std::fs::read_to_string(Path::new(ROOT).join("capabilities/main.json")).unwrap();
    let cap: Value = serde_json::from_str(&text).unwrap();
    let perms: Vec<&str> = cap["permissions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap())
        .collect();
    assert!(
        perms.contains(&"allow-guard-blocks"),
        "D7-WIRE: capability main lacks allow-guard-blocks"
    );
    let handler = std::fs::read_to_string(Path::new(ROOT).join("src/commands/mod.rs")).unwrap();
    assert!(
        handler.contains("guard_blocks::guard_blocks"),
        "D7-WIRE: the invoke handler must register guard_blocks::guard_blocks"
    );
}

/// What `guard_blocks` decides about `body` before it reaches the supervisor.
fn guard_blocks_verdict(body: &Value) -> Result<(), CommandError> {
    let params = parse::<GuardBlocksParams>(body)?;
    let hub = EngineHub::new(Box::new(NoEngine), None);
    hub.guard_blocks(params.repo_id)
}

#[test]
fn guard_blocks_accepts_params_and_rejects_bad_ids() {
    assert!(
        commands_json().iter().any(|c| c == "guard_blocks"),
        "D7-WIRE: guard_blocks is in commands.json, so its params are reachable from the webview"
    );
    assert_eq!(
        guard_blocks_verdict(&json!({"params": {"repoId": "tienda"}})),
        Err(CommandError::NotWatching),
        "D7-WIRE: {{\"params\":{{\"repoId\":\"tienda\"}}}} must be accepted"
    );
    assert_eq!(
        guard_blocks_verdict(&json!({"params": {"repoId": "a".repeat(128)}})),
        Err(CommandError::NotWatching),
        "D7-WIRE: an id of exactly 128 bytes is accepted"
    );
    let invalid = [
        json!({"params": {"repoId": "tienda", "x": 1}}),
        json!({"params": {"repoId": "tienda"}, "extra": 1}),
        json!({"params": {}}),
        json!({"params": {"repoId": 7}}),
        json!({"params": {"repoId": ""}}),
        json!({"params": {"repoId": "a".repeat(129)}}),
        json!({"params": {"repoId": "é".repeat(65)}}),
        json!({"params": {"repoId": "ti\u{0}enda"}}),
        json!({"params": {"repoId": "ti\nenda"}}),
        json!({"params": {"repoId": "ti\u{1b}]0;x\u{7}enda"}}),
        json!({"params": {"repoId": "ti\u{7f}enda"}}),
    ];
    for body in invalid {
        assert_eq!(
            guard_blocks_verdict(&body),
            Err(CommandError::InvalidParams),
            "D7-WIRE: {body} must be rejected with invalid-params"
        );
    }
}

#[test]
fn guard_blocks_without_a_supervisor_is_not_watching() {
    assert!(
        command_fns().iter().any(|c| c == "guard_blocks")
            && commands_json().iter().any(|c| c == "guard_blocks"),
        "D7-WIRE: guard_blocks is a listed #[tauri::command] that can answer not-watching"
    );
    let hub = EngineHub::new(Box::new(NoEngine), None);
    assert_eq!(
        hub.guard_blocks("tienda".to_owned()),
        Err(CommandError::NotWatching),
        "D7-WIRE: guard_blocks without a supervisor is not-watching"
    );
}

/// D7-WIRE: the guard log travels by the `Channel` of the supervisor, so no command is about the
/// log, the status or the exception, and none receives a path.
#[test]
fn the_guard_log_adds_no_ipc_command_other_than_guard_blocks() {
    let about = |name: &String| {
        ["guard", "exception", "audit"]
            .iter()
            .any(|w| name.contains(w))
    };
    let listed: Vec<String> = commands_json().into_iter().filter(about).collect();
    assert_eq!(
        listed,
        ["guard_blocks"],
        "D7-WIRE: the only guard command is guard_blocks (never guard_exception, guard_cancel…)"
    );
}

// ---------------------------------------------------------------- US-DSK-001 (T001, T002)

fn permissions() -> Vec<String> {
    let text = std::fs::read_to_string(Path::new(ROOT).join("capabilities/main.json")).unwrap();
    let cap: Value = serde_json::from_str(&text).unwrap();
    cap["permissions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn repo_commands_are_in_the_closed_list_and_the_capability() {
    assert_eq!(
        commands_json(),
        NINE_COMMANDS,
        "W2: commands.json is exactly app_info, engine_watch, engine_retry, fleet_open, guard_blocks, repo_pick, repo_add"
    );
    assert_eq!(
        command_fns(),
        commands_json(),
        "W2: the #[tauri::command] fns of src/commands are exactly the list (async ones included)"
    );
    let perms = permissions();
    let expected: Vec<String> = NINE_COMMANDS
        .iter()
        .map(|c| format!("allow-{}", c.replace('_', "-")))
        .collect();
    for permission in &expected {
        assert!(
            perms.contains(permission),
            "W2: capability main lacks {permission}"
        );
    }
    let forbidden: Vec<&String> = perms
        .iter()
        .filter(|p| p.starts_with("dialog:") || p.starts_with("core:event:"))
        .collect();
    assert!(
        forbidden.is_empty(),
        "W2: capability main must hold no dialog:* or core:event:* permission: {forbidden:?}"
    );
    let allow: Vec<&String> = perms.iter().filter(|p| p.starts_with("allow-")).collect();
    assert_eq!(
        allow.len(),
        expected.len(),
        "W2: capability main allows exactly the nine commands: {allow:?}"
    );
    let handler = std::fs::read_to_string(Path::new(ROOT).join("src/commands/mod.rs")).unwrap();
    for registered in ["repo_pick::repo_pick", "write::repo_add::repo_add"] {
        assert!(
            handler.contains(registered),
            "W2: the invoke handler must register {registered}"
        );
    }
}

#[test]
fn write_commands_live_in_commands_write_and_match_write_commands() {
    let mut declared = command_fns_in("src/commands/write");
    declared.sort();
    let mut expected: Vec<String> = WRITE_COMMANDS.iter().map(|c| (*c).to_owned()).collect();
    expected.sort();
    assert_eq!(
        WRITE_COMMANDS,
        ["repo_add"],
        "W2: WRITE_COMMANDS is exactly repo_add"
    );
    assert_eq!(
        declared, expected,
        "W2: the #[tauri::command] fns of src/commands/write are exactly WRITE_COMMANDS"
    );
    let outside: Vec<String> = command_fns()
        .into_iter()
        .filter(|c| !declared.contains(c))
        .collect();
    assert!(
        !outside.iter().any(|c| WRITE_COMMANDS.contains(&c.as_str())),
        "W2: a write command outside commands/write: {outside:?}"
    );
}

fn id_cases(field: &str) -> Vec<Value> {
    let envelope = |p: Value| json!({ "params": p });
    vec![
        envelope(json!({ field: "" })),
        envelope(json!({ field: "a".repeat(129) })),
        envelope(json!({ field: "é".repeat(65) })),
        envelope(json!({ field: "t\u{0}1" })),
        envelope(json!({ field: "t\n1" })),
        envelope(json!({ field: "t\u{1b}]0;x\u{7}1" })),
        envelope(json!({ field: "t\u{7f}1" })),
    ]
}

/// What `repo_pick` and `repo_add` decide before the supervisor: the envelope, then the id, then
/// the gate. With no session the gate is `read-only` (fails closed), so `not-watching` never shows.
fn repo_pick_verdict(body: &Value) -> Result<(), CommandError> {
    let params = parse::<RepoPickParams>(body)?;
    EngineHub::new(Box::new(NoEngine), None)
        .pick(params.candidate_id)
        .map(|_| ())
}

fn repo_add_verdict(body: &Value) -> Result<(), CommandError> {
    let params = parse::<RepoAddParams>(body)?;
    EngineHub::new(Box::new(NoEngine), None).repo_add(params.target_id)
}

#[test]
fn repo_pick_and_repo_add_reject_unknown_fields_and_bad_ids() {
    for body in [
        json!({"params": {"candidateId": "c1", "x": 1}}),
        json!({"params": {"candidateId": "c1"}, "extra": 1}),
        json!({"params": {"path": "/w/tienda"}}),
        json!({"params": {"candidateId": 7}}),
    ] {
        assert_eq!(
            repo_pick_verdict(&body),
            Err(CommandError::InvalidParams),
            "W2: repo_pick must reject {body} with invalid-params"
        );
    }
    for body in id_cases("candidateId") {
        assert_eq!(
            repo_pick_verdict(&body),
            Err(CommandError::InvalidParams),
            "W2: repo_pick must reject {body} with invalid-params"
        );
    }
    for body in [
        json!({"params": {"targetId": "t1", "x": 1}}),
        json!({"params": {"targetId": "t1"}, "extra": 1}),
        json!({"params": {}}),
        json!({"params": {"targetId": 7}}),
        json!({"params": {"path": "/w/tienda"}}),
    ] {
        assert_eq!(
            repo_add_verdict(&body),
            Err(CommandError::InvalidParams),
            "W2: repo_add must reject {body} with invalid-params"
        );
    }
    for body in id_cases("targetId") {
        assert_eq!(
            repo_add_verdict(&body),
            Err(CommandError::InvalidParams),
            "W2: repo_add must reject {body} with invalid-params"
        );
    }
    // The 128-byte limit is inclusive and `candidateId` is optional.
    assert!(
        parse::<RepoPickParams>(&json!({"params": {}})).is_ok(),
        "W2: repo_pick takes no candidateId (the folder dialog)"
    );
    assert_eq!(
        repo_add_verdict(&json!({"params": {"targetId": "a".repeat(128)}})),
        Err(CommandError::ReadOnly),
        "W2: an id of exactly 128 bytes passes the id check"
    );
}

#[test]
fn repo_add_without_a_session_is_read_only_not_not_watching() {
    let hub = EngineHub::new(Box::new(NoEngine), None);
    assert_eq!(
        hub.repo_add("t1".to_owned()),
        Err(CommandError::ReadOnly),
        "W2/P6: repo_add without a session must be read-only (the default mode fails closed)"
    );
    assert_eq!(
        serde_json::to_value(CommandError::ReadOnly).unwrap(),
        json!({"code": "read-only"}),
        "W2: ReadOnly serialises as read-only"
    );
    assert_eq!(
        serde_json::to_value(CommandError::PresenceUnavailable).unwrap(),
        json!({"code": "presence-unavailable"}),
        "W2: PresenceUnavailable serialises as presence-unavailable"
    );
}

/// The `methods::X` constant of each `.call(` or `.submit(` in `src-tauri/src`, as the method
/// name. An unknown constant fails the test: whoever adds a method decides if it is reserved.
fn called_methods() -> Vec<String> {
    use gitraptor_api::methods;
    let resolve = |ident: &str| -> &'static str {
        match ident {
            "DISCOVERY_CANDIDATES" => methods::DISCOVERY_CANDIDATES,
            "ENGINE_SNAPSHOT" => methods::ENGINE_SNAPSHOT,
            "EVENTS_UNSUBSCRIBE" => methods::EVENTS_UNSUBSCRIBE,
            "GRAPH_LANES" => methods::GRAPH_LANES,
            "GUARD_LOG" => methods::GUARD_LOG,
            "GUARD_STATUS" => methods::GUARD_STATUS,
            "PREDICTION_LIST" => methods::PREDICTION_LIST,
            "REPO_ADD" => methods::REPO_ADD,
            "REPO_LOCATE" => methods::REPO_LOCATE,
            "SCOPE_SNAPSHOT" => methods::SCOPE_SNAPSHOT,
            "SCOPE_SUBSCRIBE" => methods::SCOPE_SUBSCRIBE,
            "SESSIONS_LIST" => methods::SESSIONS_LIST,
            other => panic!("W2: the backend calls methods::{other}; add it to DAEMON_METHODS"),
        }
    };
    let mut found = std::collections::BTreeSet::new();
    for file in rust_files(&Path::new(ROOT).join("src")) {
        let text = std::fs::read_to_string(&file).unwrap();
        for opener in [".call(", ".submit("] {
            for part in text.split(opener).skip(1) {
                let arg = part.split([',', ')']).next().unwrap_or("").trim();
                if let Some(ident) = arg.strip_prefix("methods::") {
                    found.insert(resolve(ident).to_owned());
                }
            }
        }
    }
    found.into_iter().collect()
}

#[test]
fn the_backend_calls_only_the_listed_daemon_methods() {
    let mut listed: Vec<String> = DAEMON_METHODS.iter().map(|m| (*m).to_owned()).collect();
    listed.sort();
    listed.dedup();
    assert_eq!(
        called_methods(),
        listed,
        "W2/P2: the daemon methods the backend passes to link.call or submit must be exactly DAEMON_METHODS \
         (the plan's list leaves out graph.lanes, which main already calls)"
    );
}

/// The name of the function that holds the line `at` of `text`: the nearest `fn` before it.
fn enclosing_fn(text: &str, at: usize) -> String {
    text.lines()
        .take(at + 1)
        .collect::<Vec<_>>()
        .iter()
        .rev()
        .find_map(|l| {
            let t = l.trim_start();
            let t = t.strip_prefix("pub ").unwrap_or(t);
            let t = t.strip_prefix("pub(crate) ").unwrap_or(t);
            t.strip_prefix("fn ")
                .map(|r| r.split(['(', '<']).next().unwrap_or("").to_owned())
        })
        .unwrap_or_default()
}

#[test]
fn reserved_methods_are_called_only_from_the_write_handler() {
    use gitraptor_api::methods;
    let idents = [(methods::REPO_ADD, "REPO_ADD")];
    assert_eq!(
        RESERVED_DAEMON_METHODS,
        [methods::REPO_ADD],
        "W2: the reserved daemon methods are exactly repo.add"
    );
    for reserved in RESERVED_DAEMON_METHODS {
        let ident = idents
            .iter()
            .find(|(name, _)| name == reserved)
            .map(|(_, ident)| format!("methods::{ident}"))
            .expect("a reserved method this test knows");
        let mut users = Vec::new();
        for file in rust_files(&Path::new(ROOT).join("src")) {
            if file.ends_with("engine/write_gate.rs") {
                continue;
            }
            let text = std::fs::read_to_string(&file).unwrap();
            for (n, line) in text.lines().enumerate() {
                if line.trim_start().starts_with("//") || !line.contains(&ident) {
                    continue;
                }
                let name = file.file_name().unwrap().to_string_lossy().into_owned();
                users.push((name, enclosing_fn(&text, n)));
            }
        }
        assert!(
            !users.is_empty(),
            "W2/P2: {reserved} is called by nobody: write_repo_add must pass {ident} to the link"
        );
        for (file, function) in &users {
            assert!(
                file == "supervisor.rs" && function == "write_repo_add",
                "W2/P2: {reserved} appears in {file} fn {function}; only write_repo_add of supervisor.rs may pass it"
            );
        }
    }
}

#[test]
fn the_backend_never_listens_to_webview_events() {
    for file in rust_files(&Path::new(ROOT).join("src")) {
        let text = std::fs::read_to_string(&file).unwrap();
        for needle in [".listen(", "listen_any("] {
            assert!(
                !text.contains(needle),
                "W2/I-01: {} listens to webview events ({needle})",
                file.display()
            );
        }
    }
    assert!(
        !rust_files(&Path::new(ROOT).join("src")).is_empty(),
        "W2: src-tauri/src has Rust files to scan"
    );
}
