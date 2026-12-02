//! How the eight refusals of `create_worktree` and its fixed `next` are told to the agent
//! (DS-US-MCP-019 § Forma del error, D7, D11). Dedicated file (wired from `messages.rs` by one
//! line): the criteria's tests must not live in the production file.
//!
//! The codes are read from their wire names, so the test does not depend on the variants it
//! judges: a code the contract does not have yet fails here, with its name.

use gitraptor_api::mcp_view::{MCP_REFUSAL_TOKENS, McpToolError, check_token_budget};
use serde_json::json;

use super::{Lang, ToolRefusal, create_worktree_next, refusal};

/// `(code, message en, action en, message es, action es)` of the table of the Dev Spec.
const TABLE: [(&str, &str, &str, &str, &str); 8] = [
    (
        "invalid-branch",
        "Invalid branch name.",
        "Use a new Git branch name, with no options or revisions.",
        "Nombre de rama no válido.",
        "Usa un nombre de rama nuevo de Git, sin opciones ni revisiones.",
    ),
    (
        "branch-exists",
        "A branch with that name, or one that clashes with it, already exists.",
        "Choose another name; a branch is never reused.",
        "Ya existe una rama con ese nombre o que choca con él.",
        "Elige otro nombre; nunca se reutiliza una rama.",
    ),
    (
        "path-exists",
        "The path already exists.",
        "Choose another branch name; a folder is never reused.",
        "La ruta ya existe.",
        "Elige otro nombre de rama; nunca se reutiliza una carpeta.",
    ),
    (
        "invalid-location",
        "Not a valid location for a new worktree.",
        "Tell the developer to check the path template and its folder.",
        "Ubicación no válida para un worktree nuevo.",
        "Avisa al desarrollador: revisa la plantilla de ruta y su carpeta.",
    ),
    (
        "base-unconfirmed",
        "The base branch is not confirmed.",
        "The developer confirms the base branch from GitRaptor.",
        "La rama base no está confirmada.",
        "El desarrollador confirma la rama base desde GitRaptor.",
    ),
    (
        "no-free-space",
        "Too little free space on the new worktree's disk.",
        "Tell the developer to free space on that disk.",
        "Queda poco espacio libre en el disco del worktree nuevo.",
        "Avisa al desarrollador: libera espacio en ese disco.",
    ),
    (
        "repo-worktree-limit",
        "This repo already has the maximum number of worktrees created by agents.",
        "Ask the developer to remove one or raise worktree.agentRepoLimit.",
        "Este repo ya tiene el máximo de worktrees creados por agentes.",
        "Pide al desarrollador que borre alguno o que suba worktree.agentRepoLimit.",
    ),
    (
        "base-missing",
        "The base branch does not exist locally.",
        "The developer creates it or checks it in GitRaptor.",
        "La rama base no existe en local.",
        "El desarrollador la crea o la revisa en GitRaptor.",
    ),
];

fn code(name: &str) -> McpToolError {
    serde_json::from_value(json!(name))
        .unwrap_or_else(|e| panic!("McpToolError has no code `{name}`: {e}"))
}

#[test]
fn every_new_refusal_has_its_texts_in_both_languages() {
    for (name, message_en, action_en, message_es, action_es) in TABLE {
        let code = code(name);
        for (lang, message, action) in [
            (Lang::En, message_en, action_en),
            (Lang::Es, message_es, action_es),
        ] {
            let body = refusal(code, lang);
            assert_eq!(body["code"], name);
            assert_eq!(body["message"], message, "{name} ({lang:?}): message");
            assert_eq!(body["action"], action, "{name} ({lang:?}): action");
            assert!(
                body.get("params").is_none(),
                "{name}: no params (D5): {body}"
            );
        }
    }
}

/// RES-MCP-03: each refusal fits 80 tokens in both languages.
#[test]
fn every_new_refusal_fits_its_budget() {
    for (name, ..) in TABLE {
        let code = code(name);
        for lang in [Lang::En, Lang::Es] {
            let body = refusal(code, lang).to_string();
            assert!(
                !body.contains(r#""message":"""#) && !body.contains(r#""action":"""#),
                "{name} ({lang:?}) has no text: {body}"
            );
            check_token_budget(
                "RES-MCP-03",
                &format!("{name} ({lang:?})"),
                &body,
                MCP_REFUSAL_TOKENS,
            )
            .unwrap();
        }
    }
}

/// D11: with the base confirmed but not local, the agent is told what the developer does.
#[test]
fn base_missing_names_the_developers_action() {
    let missing = code("base-missing");
    let unconfirmed = code("base-unconfirmed");
    let en = refusal(missing, Lang::En);
    assert!(
        en["action"].as_str().unwrap().contains("developer")
            && en["action"].as_str().unwrap().contains("GitRaptor"),
        "{en}"
    );
    let es = refusal(missing, Lang::Es);
    assert!(
        es["action"].as_str().unwrap().contains("desarrollador"),
        "{es}"
    );
    // It is not the text of `base-unconfirmed`: its action ("confirm the base") does not fix it.
    assert_ne!(
        refusal(missing, Lang::En)["action"],
        refusal(unconfirmed, Lang::En)["action"]
    );
    assert_ne!(
        refusal(missing, Lang::En)["message"],
        refusal(unconfirmed, Lang::En)["message"]
    );
}

/// ⛔6.2: whatever `params` reach the template, the branch is not repeated.
#[test]
fn no_new_refusal_repeats_the_branch() {
    for (name, ..) in TABLE {
        let code = code(name);
        for lang in [Lang::En, Lang::Es] {
            let body = refusal(
                ToolRefusal {
                    code,
                    params: Some(json!({"branch": "feat/secret-canary", "path": "/home/u/canary"})),
                },
                lang,
            )
            .to_string();
            assert!(
                !body.contains("canary") && !body.contains("params"),
                "{name} ({lang:?}) repeats what the daemon said: {body}"
            );
        }
    }
}

/// D7: the notice is fixed text, with no placeholder, and fits its budget.
#[test]
fn the_next_text_is_fixed_and_fits() {
    assert_eq!(
        create_worktree_next(Lang::En),
        "This session stays in its worktree; to work in the new one, open an agent session in that folder."
    );
    assert_eq!(
        create_worktree_next(Lang::Es),
        "Esta sesión sigue en su worktree; para trabajar en el nuevo, abre una sesión del agente en esa carpeta."
    );
    for lang in [Lang::En, Lang::Es] {
        let next = create_worktree_next(lang);
        assert!(
            !next.contains(['{', '}', '<', '>', '%', '$']),
            "no marker in the notice: {next}"
        );
        check_token_budget("RES-MCP-03", "next", next, MCP_REFUSAL_TOKENS).unwrap();
    }
}
