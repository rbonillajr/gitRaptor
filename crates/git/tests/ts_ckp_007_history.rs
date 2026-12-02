//! TS-CKP-007 T003 (CKP007-004, -007, -013): a page of commits over Git: the walk by commit time,
//! the cursor state (`GitLogResume`), the literal filters, no email and no actor. Temporary
//! repositories only (NFR-01).

mod common;

use std::collections::HashSet;
use std::io::Write;
use std::process::Stdio;
use std::time::{Duration, Instant};

use common::Fixture;
use gitraptor_git::diff::Lookup;
use gitraptor_git::history::{
    GitLogFilter, GitLogLimits, GitLogOutcome, GitLogPage, GitLogResume, GitLogStart, GitRev,
};
use gitraptor_git::{ReaderOptions, RepoReader};

struct Spec {
    summary: String,
    author: String,
    email: String,
    body: String,
}

fn spec(summary: &str, author: &str) -> Spec {
    Spec {
        summary: summary.into(),
        author: author.into(),
        email: "t@example.com".into(),
        body: String::new(),
    }
}

/// A root branch `branch` with one commit per spec, oldest first, one second apart.
fn import(f: &Fixture, branch: &str, specs: &[Spec]) {
    let mut stream = String::new();
    for (i, s) in specs.iter().enumerate() {
        let message = format!("{}\n{}", s.summary, s.body);
        let t = 1_700_000_000 + i as i64;
        stream.push_str(&format!(
            "commit refs/heads/{branch}\nauthor {} <{}> {t} +0000\ncommitter C <c@example.com> {t} +0000\ndata {}\n{message}\n",
            s.author,
            s.email,
            message.len()
        ));
        if i == 0 {
            stream.push_str("M 644 inline f.txt\ndata 2\nf\n");
        }
        stream.push('\n');
    }
    let mut child = f
        .git_command(&f.repo, &["fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stream.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success(), "fast-import failed");
}

fn reader(f: &Fixture) -> RepoReader {
    RepoReader::open(&f.repo, &ReaderOptions::default()).unwrap()
}

fn limits(limit: usize) -> GitLogLimits {
    GitLogLimits {
        limit,
        max_examined: 10_000,
        max_summary_bytes: 256,
        max_author_bytes: 256,
        max_parents: 16,
        deadline: Instant::now() + Duration::from_secs(60),
    }
}

fn start(branch: &str) -> GitLogStart {
    GitLogStart {
        rev: GitRev::Ref(format!("refs/heads/{branch}")),
        base: None,
    }
}

fn page_of(
    f: &Fixture,
    start: &GitLogStart,
    resume: Option<&GitLogResume>,
    filter: &GitLogFilter,
    limit: usize,
) -> GitLogPage {
    match reader(f)
        .log_page(start, resume, filter, &limits(limit), &|| false)
        .expect("log_page must read the page")
    {
        Lookup::Found(GitLogOutcome::Page(p)) => p,
        other => panic!("log_page did not give a page: {other:?}"),
    }
}

fn no_filter() -> GitLogFilter {
    GitLogFilter::default()
}

fn resume_of(p: &GitLogPage) -> GitLogResume {
    GitLogResume {
        tip: p.tip.clone(),
        hidden: p.hidden.clone(),
        position: p.position,
        last: p.last.clone(),
    }
}

// ================================================================================== CKP007-004

#[test]
fn ckp007_004_pages_of_50_give_every_commit_once_newest_first() {
    let f = Fixture::with_commit();
    let specs: Vec<Spec> = (0..1_000)
        .map(|i| spec(&format!("commit {i}"), "A"))
        .collect();
    import(&f, "long", &specs);
    let st = start("long");
    let mut seen: Vec<String> = Vec::new();
    let mut dates: Vec<i64> = Vec::new();
    let mut resume: Option<GitLogResume> = None;
    let mut pages = 0;
    loop {
        let p = page_of(&f, &st, resume.as_ref(), &no_filter(), 50);
        pages += 1;
        assert!(pages <= 20, "more than 20 pages for 1.000 commits");
        assert_eq!(p.commits.len(), 50, "page {pages} holds 50 commits");
        for c in &p.commits {
            seen.push(c.id.clone());
            dates.push(c.committed_s);
        }
        assert_eq!(
            p.position,
            50 * pages as u64,
            "the position is the commits consumed so far"
        );
        assert_eq!(
            p.commits.last().unwrap().position,
            p.position,
            "the last commit carries the position after consuming it"
        );
        if !p.has_more {
            assert_eq!(pages, 20, "the last page is the 20th");
            break;
        }
        resume = Some(resume_of(&p));
    }
    assert_eq!(seen.len(), 1_000);
    assert_eq!(
        seen.iter().collect::<HashSet<_>>().len(),
        1_000,
        "every commit exactly once"
    );
    assert!(
        dates.windows(2).all(|w| w[0] >= w[1]),
        "committed time must not grow along the walk"
    );
    assert_eq!(
        seen[0],
        f.git(&["rev-parse", "refs/heads/long"]).trim(),
        "the first commit is the tip"
    );
}

#[test]
fn ckp007_004_repeating_a_page_with_the_same_resume_gives_the_same_page() {
    let f = Fixture::with_commit();
    let specs: Vec<Spec> = (0..120).map(|i| spec(&format!("c {i}"), "A")).collect();
    import(&f, "long", &specs);
    let st = start("long");
    let first = page_of(&f, &st, None, &no_filter(), 50);
    assert!(first.has_more, "120 commits do not fit in a page of 50");
    let resume = resume_of(&first);
    let a = page_of(&f, &st, Some(&resume), &no_filter(), 50);
    let b = page_of(&f, &st, Some(&resume), &no_filter(), 50);
    assert_eq!(a, b, "the same cursor gives the same page");
    assert_ne!(
        a.commits[0].id, first.commits[0].id,
        "and it is the next one"
    );
}

#[test]
fn ckp007_004_a_moved_tip_or_a_wrong_last_commit_is_tip_moved() {
    let f = Fixture::with_commit();
    let specs: Vec<Spec> = (0..120).map(|i| spec(&format!("c {i}"), "A")).collect();
    import(&f, "long", &specs);
    let st = start("long");
    let first = page_of(&f, &st, None, &no_filter(), 50);
    let mut resume = resume_of(&first);
    // The ref moves: the fixed tip is no longer the ref's.
    f.git(&[
        "update-ref",
        "refs/heads/long",
        f.git(&["rev-parse", "refs/heads/long~1"]).trim(),
    ]);
    let moved = reader(&f)
        .log_page(&st, Some(&resume), &no_filter(), &limits(50), &|| false)
        .expect("a moved tip is an outcome, not an error");
    assert!(
        matches!(moved, Lookup::Found(GitLogOutcome::TipMoved)),
        "a ref that moved gives TipMoved, got {moved:?}"
    );
    // The commit at position - 1 is not the one the cursor remembers.
    f.git(&["update-ref", "refs/heads/long", &resume.tip.clone()]);
    resume.last = Some("1".repeat(40));
    let wrong = reader(&f)
        .log_page(&st, Some(&resume), &no_filter(), &limits(50), &|| false)
        .unwrap();
    assert!(
        matches!(wrong, Lookup::Found(GitLogOutcome::TipMoved)),
        "a different last commit gives TipMoved, got {wrong:?}"
    );
}

// ================================================================================== CKP007-007

fn filtered_repo() -> Fixture {
    let f = Fixture::with_commit();
    let mut rounding = spec("Fix: Rounding in invoices", "Claude-1");
    rounding.email = "claude-1@canary.invalid".into();
    let mut ana = spec("docs: weird .*[( chars", "Ana Pérez");
    ana.email = "ana@canary.invalid".into();
    import(
        &f,
        "main2",
        &[
            spec("abc plain", "Zed"),
            rounding,
            ana,
            spec("chore: rounding of totals", "Zed"),
        ],
    );
    f
}

fn summaries(p: &GitLogPage) -> Vec<&str> {
    p.commits.iter().map(|c| c.summary.as_str()).collect()
}

fn filter(text: Option<&str>, author: Option<&str>) -> GitLogFilter {
    GitLogFilter {
        text: text.map(str::to_owned),
        author: author.map(str::to_owned),
    }
}

#[test]
fn ckp007_007_text_filter_finds_the_summary_ignoring_case_with_its_author() {
    let f = filtered_repo();
    let p = page_of(
        &f,
        &start("main2"),
        None,
        &filter(Some("rounding"), None),
        50,
    );
    assert_eq!(
        summaries(&p),
        ["chore: rounding of totals", "Fix: Rounding in invoices"],
        "both summaries with `rounding`, newest first, the case of the commit ignored"
    );
    assert_eq!(p.commits[1].author, "Claude-1", "the author name travels");
    assert_eq!(p.examined, 4, "the four commits were examined");
}

#[test]
fn ckp007_007_author_filter_ignores_case_and_never_reads_the_body() {
    let f = filtered_repo();
    let p = page_of(
        &f,
        &start("main2"),
        None,
        &filter(None, Some("claude-1")),
        50,
    );
    assert_eq!(summaries(&p), ["Fix: Rounding in invoices"]);
    let p = page_of(&f, &start("main2"), None, &filter(None, Some("rez")), 50);
    assert_eq!(p.commits.len(), 1, "a substring of `Ana Pérez` matches");
    assert_eq!(p.commits[0].author, "Ana Pérez");
}

#[test]
fn ckp007_007_pattern_characters_are_literal() {
    let f = filtered_repo();
    let p = page_of(&f, &start("main2"), None, &filter(Some(".*[("), None), 50);
    assert_eq!(
        summaries(&p),
        ["docs: weird .*[( chars"],
        "`.*[(` is searched as text, not as a pattern"
    );
    let p = page_of(&f, &start("main2"), None, &filter(Some("a.c"), None), 50);
    assert!(
        p.commits.is_empty(),
        "`a.c` must not match `abc`: the dot is a dot, got {:?}",
        summaries(&p)
    );
}

#[test]
fn ckp007_007_text_and_author_are_both_required() {
    let f = filtered_repo();
    let both = page_of(
        &f,
        &start("main2"),
        None,
        &filter(Some("rounding"), Some("claude")),
        50,
    );
    assert_eq!(summaries(&both), ["Fix: Rounding in invoices"]);
    let none = page_of(
        &f,
        &start("main2"),
        None,
        &filter(Some("rounding"), Some("ana")),
        50,
    );
    assert!(
        none.commits.is_empty(),
        "`rounding` is not by `ana`: both filters must hold, got {:?}",
        summaries(&none)
    );
}

#[test]
fn ckp007_007_no_email_is_read_or_carried() {
    let f = filtered_repo();
    let p = page_of(&f, &start("main2"), None, &no_filter(), 50);
    assert_eq!(p.commits.len(), 4);
    let text = format!("{p:?}");
    assert!(
        !text.contains("canary.invalid") && !text.contains("example.com"),
        "an email reached the page: {text}"
    );
}

// ================================================================================== CKP007-013

#[test]
fn ckp007_013_co_authored_by_is_neither_an_author_nor_searched() {
    let f = Fixture::with_commit();
    let mut co = spec("feat: payment retry", "Ana Pérez");
    co.body = "\nCo-Authored-By: Claude <noreply@anthropic.com>\n".into();
    import(&f, "co", &[co]);
    let all = page_of(&f, &start("co"), None, &no_filter(), 50);
    assert_eq!(all.commits.len(), 1);
    assert_eq!(
        all.commits[0].author, "Ana Pérez",
        "the author is the Git author"
    );
    assert_ne!(all.commits[0].author.to_lowercase(), "claude");
    assert_eq!(
        all.commits[0].summary, "feat: payment retry",
        "only the first line travels, never the trailer"
    );
    let by_author = page_of(&f, &start("co"), None, &filter(None, Some("claude")), 50);
    assert!(
        by_author.commits.is_empty(),
        "the trailer is not an author: `claude` must not find the commit"
    );
    let by_text = page_of(&f, &start("co"), None, &filter(Some("claude"), None), 50);
    assert!(
        by_text.commits.is_empty(),
        "the body is not searched: `claude` must not find the commit"
    );
}
