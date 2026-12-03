//! US-DSK-001 W5: `Client::accepted_capabilities` returns the `AcceptResult` of `connection.accept`,
//! and nothing when the client sent no `connection.accept`. A test server in a private temporary
//! folder (NFR-01) plays the daemon.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use gitraptor_api::PROTOCOL_VERSION;
use gitraptor_api::client::{Client, transport};
use gitraptor_api::messages::ClientKind;
use gitraptor_api::methods;
use serde_json::{Value, json};

/// A capability the client understands and asks for (not a legacy one).
const ANNOUNCED: &str = "scope.activity";
const ALSO_ANNOUNCED: &str = "guard.authorship";

/// `announced`: what `hello` lists; `accepted`: what `connection.accept` answers.
fn serve(runtime: &Path, announced: Vec<&'static str>, accepted: Vec<&'static str>) {
    let listener = UnixListener::bind(transport::socket_path(runtime)).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let (announced, accepted) = (announced.clone(), accepted.clone());
            std::thread::spawn(move || answer(stream, &announced, &accepted));
        }
    });
}

fn answer(stream: UnixStream, announced: &[&str], accepted: &[&str]) {
    let mut writer = stream.try_clone().unwrap();
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { return };
        let Ok(request) = serde_json::from_str::<Value>(&line) else {
            return;
        };
        let id = request["id"].clone();
        let reply = match request["method"].as_str().unwrap_or_default() {
            methods::HELLO => json!({
                "jsonrpc": "2.0", "id": id,
                "result": {
                    "protocol": PROTOCOL_VERSION,
                    "binary_version": "0.1.0",
                    "instance_id": "test-instance",
                    "daemon_pid": std::process::id(),
                    "profile": "full",
                    "max_message_bytes": 1_048_576,
                    "methods": ["connection.accept"],
                    "capabilities": announced
                }
            }),
            methods::CONNECTION_ACCEPT => json!({
                "jsonrpc": "2.0", "id": id, "result": { "capabilities": accepted }
            }),
            _ => json!({
                "jsonrpc": "2.0", "id": id,
                "error": { "code": -32601, "message": "method not found" }
            }),
        };
        let mut out = serde_json::to_vec(&reply).unwrap();
        out.push(b'\n');
        if writer.write_all(&out).is_err() {
            return;
        }
    }
}

fn private_runtime() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let runtime = tmp.path().join("run");
    std::fs::create_dir(&runtime).unwrap();
    std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
    (tmp, runtime)
}

#[test]
fn w5_accepted_capabilities_is_what_connection_accept_answered() {
    let (_tmp, runtime) = private_runtime();
    // The daemon announces two and accepts one: the answer, not the announcement, is what counts.
    serve(&runtime, vec![ANNOUNCED, ALSO_ANNOUNCED], vec![ANNOUNCED]);
    let client = Client::connect(&runtime, ClientKind::Cli, PROTOCOL_VERSION).unwrap();
    assert_eq!(
        client.accepted_capabilities(),
        [ANNOUNCED.to_owned()],
        "W5: accepted_capabilities must be the capabilities of the connection.accept answer"
    );
}

#[test]
fn w5_accepted_capabilities_is_empty_without_connection_accept() {
    let (_tmp, runtime) = private_runtime();
    // Nothing announced: the client has nothing to ask, so it sends no connection.accept.
    serve(&runtime, vec![], vec![ANNOUNCED]);
    let client = Client::connect(&runtime, ClientKind::Cli, PROTOCOL_VERSION).unwrap();
    assert!(
        client.accepted_capabilities().is_empty(),
        "W5: without connection.accept, accepted_capabilities must be empty"
    );
}
