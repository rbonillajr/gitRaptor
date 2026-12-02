//! Unit tests of the cursor table (TS-CKP-007, CKP007-005).

use std::time::{Duration, Instant};

use gitraptor_api::history::{LOG_CURSOR_LEN, LOG_CURSOR_TTL_MS, LogRev, MAX_LOG_CURSORS};

use super::{LogCursorEntry, LogCursors, LogKey};

fn entry(position: u64, issued: Instant) -> LogCursorEntry {
    LogCursorEntry {
        repo_id: "r1".into(),
        params: LogKey {
            rev: LogRev::Ref("refs/heads/main".into()),
            base: None,
            text: None,
            author: None,
        },
        tip: "1".repeat(40),
        hidden: None,
        position,
        last: Some("2".repeat(40)),
        examined_total: position,
        issued,
    }
}

#[test]
fn ckp007_005_a_handle_is_32_lowercase_hex_and_returns_its_entry() {
    let now = Instant::now();
    let mut table = LogCursors::default();
    let id = table
        .mint(entry(50, now), now)
        .expect("mint must give a handle");
    assert_eq!(id.len(), LOG_CURSOR_LEN, "a handle is 32 characters");
    assert!(
        id.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "a handle is lowercase hex: {id}"
    );
    let got = table
        .get(&id, now)
        .expect("get must find a handle just minted");
    assert_eq!(got.position, 50);
    assert_eq!(got.repo_id, "r1");
    assert!(table.get(&"0".repeat(32), now).is_none(), "unknown handle");
}

#[test]
fn ckp007_005_a_cursor_older_than_ten_minutes_is_not_admitted() {
    let now = Instant::now();
    let ttl = Duration::from_millis(LOG_CURSOR_TTL_MS);
    let mut table = LogCursors::default();
    let id = table.mint(entry(50, now), now).expect("mint");
    assert!(
        table.get(&id, now + ttl - Duration::from_secs(1)).is_some(),
        "a cursor just under 10 minutes old is still valid"
    );
    assert!(
        table.get(&id, now + ttl).is_none(),
        "a cursor of 10 minutes is expired"
    );
    assert!(
        table
            .get(&id, now + ttl + Duration::from_secs(60))
            .is_none(),
        "a cursor of more than 10 minutes is expired"
    );
}

#[test]
fn ckp007_005_the_table_keeps_8_and_drops_the_oldest() {
    let now = Instant::now();
    let mut table = LogCursors::default();
    let ids: Vec<String> = (0..=MAX_LOG_CURSORS)
        .map(|i| table.mint(entry(i as u64, now), now).expect("mint"))
        .collect();
    assert_eq!(ids.len(), 9);
    assert!(
        table.get(&ids[0], now).is_none(),
        "the first cursor is gone after emitting 9"
    );
    for id in &ids[1..] {
        assert!(table.get(id, now).is_some(), "the 8 newest stay");
    }
}

#[test]
fn ckp007_005_a_cursor_is_not_consumed_by_reading_it() {
    let now = Instant::now();
    let mut table = LogCursors::default();
    let id = table.mint(entry(7, now), now).expect("mint");
    for _ in 0..3 {
        assert_eq!(table.get(&id, now).map(|e| e.position), Some(7));
    }
}
