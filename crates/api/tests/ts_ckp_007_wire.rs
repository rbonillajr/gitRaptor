//! TS-CKP-007 (CKP007-001, DS § Contrato de API): the wire of `refs.list` and `log.page` and their
//! place in the method registry. The types come from `gitraptor_api::{refs, history}`.

use gitraptor_api::capability::CAPABILITIES_PROTOCOL;
use gitraptor_api::history::{LogCut, LogOutcome, LogPage, LogPageParams, LogRev, RestartReason};
use gitraptor_api::methods::{self, GROUPS};
use gitraptor_api::refs::{RefsCut, RefsList, RefsListParams, RefsOutcome};
use serde_json::{Value, json};

fn declared(module: &str, name: &str) {
    let group = GROUPS
        .iter()
        .find(|g| g.module == module)
        .unwrap_or_else(|| panic!("the `{module}` module is missing from methods::GROUPS (D1)"));
    let spec = group
        .methods
        .iter()
        .find(|m| m.name == name)
        .unwrap_or_else(|| panic!("`{name}` is not declared in the `{module}` group (D1)"));
    assert!(!spec.mcp, "{name} must not be offered to raptor-mcp (D2)");
    assert!(!spec.reserved, "{name} is not a reserved command");
    assert_eq!(
        spec.since, CAPABILITIES_PROTOCOL,
        "{name} is declared .since(CAPABILITIES_PROTOCOL) (D1)"
    );
    assert!(
        group.error_block.is_none() && group.errors.is_empty(),
        "{name} has no error block of its own (D16)"
    );
    assert!(methods::METHODS.iter().any(|m| m.name == name));
}

#[test]
fn ckp007_001_methods_are_declared_for_the_full_profile_only() {
    assert_eq!(methods::REFS_LIST, "refs.list");
    assert_eq!(methods::LOG_PAGE, "log.page");
    declared("refs", "refs.list");
    declared("log", "log.page");
}

#[test]
fn ckp007_001_log_page_wire_matches_the_contract_examples() {
    let oid = "3f1c".repeat(10);
    let parent = "9a0b".repeat(10);
    let page = json!({
        "computed_at_utc_ms": 1796000000000_i64,
        "outcome": {"state": "page",
            "commits": [{"oid": oid, "parents": [parent], "parents_total": 1,
                "summary": {"untrusted": "fix: rounding in invoices"},
                "author": {"untrusted": "claude-1"},
                "committed_utc_ms": 1795990000000_i64}],
            "examined": 1200, "examined_total": 1200, "has_more": false}
    });
    let restart = json!({
        "computed_at_utc_ms": 1796000005000_i64,
        "outcome": {"state": "restart", "reason": "tip-moved"}
    });
    let unavailable = json!({
        "computed_at_utc_ms": 1796000005000_i64,
        "outcome": {"state": "repo-unavailable"}
    });
    for (label, example) in [
        ("page", page),
        ("restart", restart),
        ("repo-unavailable", unavailable),
    ] {
        let parsed: LogPage = serde_json::from_value(example.clone())
            .unwrap_or_else(|e| panic!("the {label} example does not deserialize: {e}"));
        assert_eq!(
            serde_json::to_value(&parsed).unwrap(),
            example,
            "the {label} example must serialize back to the same wire"
        );
    }
    let parsed: LogPage = serde_json::from_value(json!({
        "computed_at_utc_ms": 1, "outcome": {"state": "restart", "reason": "expired"}
    }))
    .unwrap();
    assert!(matches!(
        parsed.outcome,
        LogOutcome::Restart {
            reason: RestartReason::Expired
        }
    ));
    assert_eq!(
        serde_json::to_value(LogCut::WalkLimit).unwrap(),
        "walk-limit"
    );
}

#[test]
fn ckp007_001_log_page_params_use_the_externally_tagged_rev() {
    let params: LogPageParams = serde_json::from_value(json!({
        "repo_id": "r1", "rev": {"ref": "refs/heads/main"},
        "base": {"oid": "1".repeat(40)}, "text": "rounding", "limit": 50
    }))
    .unwrap();
    assert_eq!(params.rev, LogRev::Ref("refs/heads/main".into()));
    assert_eq!(params.base, Some(LogRev::Oid("1".repeat(40))));
    assert_eq!(params.cursor, None);
}

#[test]
fn ckp007_001_an_extra_field_is_rejected_by_the_params() {
    for extra in ["agent", "path", "extra"] {
        let mut log: Value = json!({"repo_id": "r1", "rev": {"ref": "refs/heads/main"}});
        log[extra] = json!("x");
        assert!(
            serde_json::from_value::<LogPageParams>(log).is_err(),
            "log.page must reject the extra field `{extra}`"
        );
        let mut refs: Value = json!({"repo_id": "r1"});
        refs[extra] = json!("x");
        assert!(
            serde_json::from_value::<RefsListParams>(refs).is_err(),
            "refs.list must reject the extra field `{extra}`"
        );
    }
    assert!(
        serde_json::from_value::<LogPageParams>(json!({
            "repo_id": "r1", "rev": {"ref": "refs/heads/main", "oid": "1"}
        }))
        .is_err(),
        "a rev with two forms is malformed"
    );
}

#[test]
fn ckp007_001_refs_list_wire_matches_the_contract_example() {
    let tip = "a1b2".repeat(10);
    let example = json!({
        "computed_at_utc_ms": 1796000006000_i64,
        "outcome": {"state": "listed", "total": 2, "has_more": true, "cut": "count",
            "refs": [
                {"name": {"untrusted": "refs/heads/feat-pagos"}, "kind": "local", "tip": tip,
                 "worktree": {"untrusted": "/w/pagos"},
                 "tracking": {"upstream": {"untrusted": "origin/feat-pagos"},
                     "counts": {"state": "counted",
                         "ahead": {"count": 2, "exact": true},
                         "behind": {"count": 0, "exact": true}}}},
                {"name": {"untrusted": "refs/remotes/origin/main"}, "kind": "remote", "tip": tip}
            ]}
    });
    let parsed: RefsList = serde_json::from_value(example.clone())
        .unwrap_or_else(|e| panic!("the refs.list example does not deserialize: {e}"));
    assert_eq!(serde_json::to_value(&parsed).unwrap(), example);
    assert!(matches!(
        parsed.outcome,
        RefsOutcome::Listed {
            cut: Some(RefsCut::Count),
            ..
        }
    ));
    let unavailable: RefsList = serde_json::from_value(json!({
        "computed_at_utc_ms": 1, "outcome": {"state": "repo-unavailable"}
    }))
    .unwrap();
    assert!(matches!(
        unavailable.outcome,
        RefsOutcome::RepoUnavailable {}
    ));
}
