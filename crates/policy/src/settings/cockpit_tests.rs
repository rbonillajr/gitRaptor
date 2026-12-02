//! US-MCP-019 T002: `cockpit.worktreePathTemplate` and `worktree.agentRepoLimit` in the settings
//! documents. Child module of `settings`, attached there with
//! `#[cfg(test)] #[path = "cockpit_tests.rs"] mod cockpit_tests;`.
//!
//! The precedence (the local level wins over the profile) belongs to the reader of the two
//! documents, which lives in `gitraptor-core`; here each level is checked on its own.

use serde_json::Value;

use super::{Level, Location, Parsed, SourceKind, SourceStatus, parse_document, schema};

const TEMPLATE: &str = "~/orca/workspaces/<repo>/<rama>";

fn parse(json: &str, level: Level) -> Parsed {
    let source = match level {
        Level::Profile => SourceKind::Profile,
        Level::Local => SourceKind::Local,
        Level::Team => SourceKind::Floor,
    };
    parse_document(json.as_bytes(), level, source)
}

fn codes(p: &Parsed) -> Vec<&'static str> {
    p.diagnostics.iter().map(|d| d.code.as_str()).collect()
}

fn at(p: &Parsed) -> Vec<String> {
    p.diagnostics
        .iter()
        .map(|d| match &d.location {
            Some(Location::Pointer(s)) => s.clone(),
            other => format!("{other:?}"),
        })
        .collect()
}

fn template_of(p: &Parsed) -> Option<String> {
    p.applicable()?
        .cockpit
        .as_ref()?
        .worktree_path_template
        .clone()
}

fn limit_of(p: &Parsed) -> Option<u32> {
    p.applicable()?.worktree.as_ref()?.agent_repo_limit
}

fn template_doc(template: &str) -> String {
    format!(r#"{{"cockpit":{{"worktreePathTemplate":"{template}"}}}}"#)
}

#[test]
fn the_template_is_read_from_the_profile_and_from_the_personal_local() {
    for level in [Level::Profile, Level::Local] {
        let p = parse(&template_doc(TEMPLATE), level);
        assert!(
            codes(&p).is_empty(),
            "{level:?} admits cockpit.worktreePathTemplate: {:?}",
            at(&p)
        );
        assert_eq!(p.status, SourceStatus::Readable, "{level:?}");
        assert_eq!(
            template_of(&p).as_deref(),
            Some(TEMPLATE),
            "{level:?}: the template is read into Settings.cockpit.worktree_path_template"
        );
    }
}

#[test]
fn the_team_level_ignores_the_template_with_a_diagnostic() {
    let p = parse(&template_doc(TEMPLATE), Level::Team);
    assert_eq!(
        codes(&p),
        ["key-not-allowed-at-level"],
        "a repo cannot decide where GitRaptor writes"
    );
    assert_eq!(at(&p), ["/cockpit/worktreePathTemplate"]);
    assert_eq!(template_of(&p), None, "the team's template has no effect");
}

#[test]
fn an_invalid_template_is_dropped_with_a_diagnostic_and_the_level_still_applies() {
    // The key exists: a valid value is read, so a dropped one is not "an unknown key".
    assert_eq!(
        template_of(&parse(&template_doc(TEMPLATE), Level::Profile)).as_deref(),
        Some(TEMPLATE),
        "a valid template is read"
    );
    for bad in [
        "relative/<rama>",
        "$HOME/<rama>",
        "/code/<nothing>/<rama>",
        "/code/../<rama>",
        "//server/share/<rama>",
    ] {
        let doc = format!(
            r#"{{"cockpit":{{"worktreePathTemplate":"{bad}"}},"engine":{{"idleThresholdMinutes":15}}}}"#
        );
        let p = parse(&doc, Level::Profile);
        assert!(
            !p.diagnostics.is_empty(),
            "`{bad}` must come with a diagnostic"
        );
        assert!(
            p.diagnostics
                .iter()
                .all(|d| !matches!(&d.location, Some(Location::Pointer(s)) if s.contains(bad))),
            "a diagnostic never carries the value (SEC-11)"
        );
        assert_eq!(
            at(&p),
            ["/cockpit/worktreePathTemplate"],
            "`{bad}`: the diagnostic names the key"
        );
        assert!(
            !codes(&p).contains(&"unknown-key"),
            "`{bad}`: the key is known; its value is what does not serve"
        );
        assert_ne!(
            p.status,
            SourceStatus::Ignored,
            "`{bad}`: a template that does not parse does not invalidate the level"
        );
        assert_eq!(template_of(&p), None, "`{bad}`: the default rules");
        assert_eq!(
            p.applicable()
                .and_then(|s| s.engine.as_ref())
                .and_then(|e| e.idle_threshold_minutes),
            Some(15),
            "`{bad}`: the other keys of the level still apply"
        );
    }
}

#[test]
fn the_repo_ceiling_follows_its_levels_and_its_range() {
    let doc = |n: u32| format!(r#"{{"worktree":{{"agentRepoLimit":{n}}}}}"#);
    for level in [Level::Profile, Level::Local] {
        for n in [1, 2, 32, 256] {
            let p = parse(&doc(n), level);
            assert!(codes(&p).is_empty(), "{level:?} {n}: {:?}", at(&p));
            assert_eq!(
                limit_of(&p),
                Some(n),
                "{level:?}: {n} is in range (1 to 256)"
            );
        }
        for n in [0, 257, 100_000] {
            let p = parse(&doc(n), level);
            assert_eq!(
                at(&p),
                ["/worktree/agentRepoLimit"],
                "{level:?}: {n} is out of range and says so"
            );
            assert_eq!(
                limit_of(&p),
                None,
                "{level:?}: {n} never applies; the default (32) rules"
            );
        }
    }
    let p = parse(&doc(2), Level::Team);
    assert_eq!(codes(&p), ["key-not-allowed-at-level"]);
    assert_eq!(at(&p), ["/worktree/agentRepoLimit"]);
    assert_eq!(limit_of(&p), None, "the team's ceiling has no effect");
}

/// Follows a `$ref` of the generated schema to its definition.
fn definition<'a>(schema: &'a Value, node: &'a Value) -> &'a Value {
    match node.get("$ref").and_then(Value::as_str) {
        Some(reference) => {
            let name = reference.trim_start_matches("#/$defs/");
            &schema["$defs"][name]
        }
        None => node,
    }
}

#[test]
fn the_generated_schema_has_the_sections_with_their_levels() {
    let generated = schema::generate();
    let levels = |section: &str, key: &str| -> Value {
        let node = &generated["properties"][section];
        assert!(
            !node.is_null(),
            "the schema has no `{section}` section: {:?}",
            generated["properties"]
                .as_object()
                .map(|p| p.keys().collect::<Vec<_>>())
        );
        definition(&generated, node)["properties"][key]["x-gitraptor-levels"].clone()
    };
    assert_eq!(
        levels("cockpit", "worktreePathTemplate"),
        serde_json::json!(["profile", "local"]),
        "cockpit.worktreePathTemplate: profile and local only"
    );
    assert_eq!(
        levels("worktree", "agentRepoLimit"),
        serde_json::json!(["profile", "local"]),
        "worktree.agentRepoLimit: profile and local only"
    );
    let limit = &definition(&generated, &generated["properties"]["worktree"])["properties"]["agentRepoLimit"];
    assert_eq!(
        (&limit["minimum"], &limit["maximum"]),
        (&serde_json::json!(1), &serde_json::json!(256)),
        "worktree.agentRepoLimit is 1 to 256"
    );
    // The versioned schema is the generated one (drift test of `schema`), so the embedded
    // copy has the sections too.
    let embedded: Value = serde_json::from_str(schema::EMBEDDED).expect("embedded schema");
    assert!(
        embedded["properties"]["cockpit"].is_object()
            && embedded["properties"]["worktree"].is_object(),
        "the embedded schema must carry the new sections"
    );
}
