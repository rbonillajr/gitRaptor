//! W1 (DS-US-DSK-001 T001): the write gate decides the mode from the connection's `hello` and
//! admits or refuses writes and picks. `HelloResult` values are built by hand: no daemon.
//!
//! Assumed public items (Dev Spec § Firmas del stack, T001 and the critic round): everything in
//! `engine::write_gate`, `CommandError::{ReadOnly, PresenceUnavailable}`, plus
//! `write_gate::refusal_line(command, code) -> String` and
//! `write_gate::capture_refusals(|| …) -> Vec<String>` (what `admit` and `admit_read` log).

use gitraptor_api::actor::{Actor, AgentKind, AgentOrigin};
use gitraptor_api::catalog::Layer;
use gitraptor_api::messages::{ConnectionProfile, HelloResult};
use gitraptor_api::scope::ConnectionRequester;
use gitraptor_desktop::engine::write_gate::{
    CAP_OS_FACTOR, SharedMode, WRITE_COMMANDS, WriteKind, WriteMode, admit, admit_read,
    capture_refusals, mode_for, refusal_line, restricted,
};
use gitraptor_desktop::ipc::CommandError;

const DESKTOP: &str = "connection.desktop";

fn person() -> Option<ConnectionRequester> {
    Some(ConnectionRequester::Resolved {
        actor: Actor::Unattributed,
        layer: Layer::Cockpit,
        confirmable: true,
    })
}

fn agent() -> Option<ConnectionRequester> {
    Some(ConnectionRequester::Resolved {
        actor: Actor::Agent {
            kind: AgentKind::ClaudeCode,
            name: None,
            origin: AgentOrigin::Detected,
        },
        layer: Layer::Mcp,
        confirmable: false,
    })
}

fn hello(
    profile: ConnectionProfile,
    requester: Option<ConnectionRequester>,
    methods: &[&str],
    capabilities: &[&str],
) -> HelloResult {
    HelloResult {
        protocol: gitraptor_api::PROTOCOL_VERSION,
        binary_version: "0.1.0".to_owned(),
        instance_id: "test-instance".to_owned(),
        daemon_pid: 1,
        profile,
        max_message_bytes: 1_048_576,
        methods: methods.iter().map(|m| (*m).to_owned()).collect(),
        requester,
        capabilities: Some(capabilities.iter().map(|c| (*c).to_owned()).collect()),
    }
}

fn full(methods: &[&str], capabilities: &[&str]) -> HelloResult {
    hello(ConnectionProfile::Full, person(), methods, capabilities)
}

fn accepted(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| (*n).to_owned()).collect()
}

#[test]
fn mcp_profile_is_read_only() {
    let h = hello(
        ConnectionProfile::Mcp,
        person(),
        &[DESKTOP],
        &[CAP_OS_FACTOR],
    );
    assert_eq!(
        mode_for(&h, &accepted(&[CAP_OS_FACTOR])),
        WriteMode::ReadOnly,
        "W1: the mcp profile must be read-only even with the factor accepted"
    );
}

#[test]
fn an_agent_requester_is_read_only() {
    let h = hello(
        ConnectionProfile::Full,
        agent(),
        &[DESKTOP],
        &[CAP_OS_FACTOR],
    );
    assert_eq!(
        mode_for(&h, &accepted(&[CAP_OS_FACTOR])),
        WriteMode::ReadOnly,
        "W1: an agent requester must be read-only"
    );
}

#[test]
fn an_unverified_requester_is_read_only() {
    for requester in [Some(ConnectionRequester::Unverified), None] {
        let h = hello(
            ConnectionProfile::Full,
            requester.clone(),
            &[DESKTOP],
            &[CAP_OS_FACTOR],
        );
        assert_eq!(
            mode_for(&h, &accepted(&[CAP_OS_FACTOR])),
            WriteMode::ReadOnly,
            "W1: an unverified or absent requester ({requester:?}) must be read-only"
        );
    }
}

#[test]
fn full_without_the_capability_is_copy_only() {
    let h = full(&[DESKTOP], &[]);
    assert_eq!(
        mode_for(&h, &[]),
        WriteMode::CopyOnly,
        "W1: a person on the full profile without presence.os-factor must be copy-only"
    );
}

#[test]
fn os_factor_needs_the_accepted_capability_and_connection_desktop() {
    // M-01: announced in hello but not accepted by this connection.
    let announced_only = full(&[DESKTOP], &[CAP_OS_FACTOR]);
    assert_eq!(
        mode_for(&announced_only, &[]),
        WriteMode::CopyOnly,
        "W1/M-01: a capability announced but not accepted must give copy-only"
    );
    // Accepted, but the connection is not of the desktop class.
    let not_desktop = full(&["hello"], &[CAP_OS_FACTOR]);
    assert_eq!(
        mode_for(&not_desktop, &accepted(&[CAP_OS_FACTOR])),
        WriteMode::CopyOnly,
        "W1/M-01: accepted without connection.desktop in hello.methods must give copy-only"
    );
    // Both.
    assert_eq!(
        mode_for(&announced_only, &accepted(&[CAP_OS_FACTOR])),
        WriteMode::OsFactor,
        "W1/M-01: accepted capability and connection.desktop must give os-factor"
    );
}

#[test]
fn read_only_refuses_writes_and_picks() {
    assert_eq!(
        admit(WriteMode::ReadOnly, WriteKind::PerAction, "repo_add").err(),
        Some(CommandError::ReadOnly),
        "W1: admit in read-only must be Err(ReadOnly)"
    );
    assert_eq!(
        admit_read(WriteMode::ReadOnly, "repo_pick"),
        Err(CommandError::ReadOnly),
        "W1: admit_read in read-only must be Err(ReadOnly)"
    );
}

#[test]
fn copy_only_refuses_writes_with_presence_unavailable() {
    assert_eq!(
        admit(WriteMode::CopyOnly, WriteKind::PerAction, "repo_add").err(),
        Some(CommandError::PresenceUnavailable),
        "W1: admit in copy-only must be Err(PresenceUnavailable)"
    );
    assert_eq!(
        admit_read(WriteMode::CopyOnly, "repo_pick"),
        Ok(()),
        "W1: admit_read in copy-only must let the pick through"
    );
}

#[test]
fn os_factor_admits_per_action_with_a_token() {
    assert!(
        admit(WriteMode::OsFactor, WriteKind::PerAction, "repo_add").is_ok(),
        "W1: admit in os-factor must give a WriteToken"
    );
    assert_eq!(
        admit_read(WriteMode::OsFactor, "repo_pick"),
        Ok(()),
        "W1: admit_read in os-factor must let the pick through"
    );
}

#[test]
fn restricted_is_the_rule_moved_from_the_supervisor() {
    let cases = [
        (ConnectionProfile::Mcp, person(), true),
        (ConnectionProfile::Full, agent(), true),
        (
            ConnectionProfile::Full,
            Some(ConnectionRequester::Unverified),
            true,
        ),
        (ConnectionProfile::Full, None, true),
        (ConnectionProfile::Full, person(), false),
    ];
    for (profile, requester, expected) in cases {
        let h = hello(profile, requester.clone(), &[], &[]);
        assert_eq!(
            restricted(&h),
            expected,
            "W1: restricted({profile:?}, {requester:?}) must be {expected}"
        );
    }
}

#[test]
fn a_new_shared_mode_is_read_only_and_keeps_what_is_stored() {
    let shared = SharedMode::new();
    assert_eq!(
        shared.load(),
        WriteMode::ReadOnly,
        "W1: a new SharedMode must start read-only"
    );
    for mode in [
        WriteMode::OsFactor,
        WriteMode::CopyOnly,
        WriteMode::ReadOnly,
    ] {
        shared.store(mode);
        assert_eq!(shared.load(), mode, "W1: store({mode:?}) then load");
    }
}

#[test]
fn write_commands_are_exactly_repo_add() {
    assert_eq!(
        WRITE_COMMANDS,
        ["repo_add"],
        "W1: WRITE_COMMANDS must be exactly repo_add"
    );
}

#[test]
fn a_refusal_logs_desktop_write_refused_without_paths() {
    let lines = capture_refusals(|| {
        drop(admit(WriteMode::ReadOnly, WriteKind::PerAction, "repo_add"));
        drop(admit(WriteMode::CopyOnly, WriteKind::PerAction, "repo_add"));
        drop(admit_read(WriteMode::ReadOnly, "repo_pick"));
        // Admitted calls leave no line.
        drop(admit(WriteMode::OsFactor, WriteKind::PerAction, "repo_add"));
        drop(admit_read(WriteMode::CopyOnly, "repo_pick"));
    });
    assert_eq!(
        lines,
        [
            refusal_line("repo_add", "read-only"),
            refusal_line("repo_add", "presence-unavailable"),
            refusal_line("repo_pick", "read-only"),
        ],
        "W1/L-04: each refusal (and only a refusal) must leave one desktop_write_refused line"
    );
    for line in &lines {
        assert!(
            line.starts_with("desktop_write_refused ")
                && line.contains("command=")
                && line.contains("code=")
                && !line.contains('/')
                && !line.contains('\n'),
            "W1/L-04: the line must be one key=value line with command and code and no path: {line:?}"
        );
    }
}
