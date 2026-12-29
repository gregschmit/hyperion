//! What a run's command gets on stdin.

use loco_rs::prelude::*;
use m8r::{
    app::App,
    models::{
        repos,
        tasks::Items,
        watchlist_items::{self, Action, Category},
    },
    prompts::{self, Context, RUN_PROMPT, STARTER, VARIABLES},
};
use serial_test::serial;

use crate::support;

const REQUESTS: Items = Items::Of(Category::Requests);
const ISSUES: Items = Items::Of(Category::Issues);

/// Two repos and a watchlist of five. In the first repo: an issue, a high MR with a note,
/// an MR to review, and a high issue. In the second: one MR.
async fn watchlist(ctx: &AppContext) -> (repos::Model, repos::Model) {
    let one = support::repo(&ctx.db, "~/git/g/p", "https://git.example.com/g/p").await;
    let two = support::repo(&ctx.db, "~/git/o/r", "https://github.com/o/r").await;
    for (url, priority, note, action) in [
        ("https://git.example.com/g/p/-/issues/1", "medium", "", ""),
        (
            "https://git.example.com/g/p/-/merge_requests/2",
            "high",
            "Ship by <Friday>",
            "",
        ),
        (
            "https://git.example.com/g/p/-/merge_requests/3",
            "medium",
            "",
            "review",
        ),
        ("https://git.example.com/g/p/-/issues/4", "high", "", ""),
        ("https://github.com/o/r/pull/5", "medium", "Theirs", ""),
    ] {
        let params = watchlist_items::Params {
            url: url.to_string(),
            changes: watchlist_items::Changes {
                priority: Some(priority.to_string()),
                note: Some(note.to_string()),
                action: Some(action.to_string()),
            },
        };
        let listed = watchlist_items::Model::create(&ctx.db, &params).await;
        listed.unwrap().unwrap();
    }
    (one, two)
}

/// What a prompt gets in `repo`, for a task that takes `items`, and `max_items` of them.
async fn context(
    ctx: &AppContext,
    repo: Option<&repos::Model>,
    items: Items,
    max_items: u32,
) -> Context {
    let loaded = Context::load(&ctx.db, repo, items, None, max_items).await;
    loaded.unwrap()
}

#[tokio::test]
#[serial]
async fn a_prompt_gets_each_part_where_it_says() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = &boot.app_context;
    let (repo, _) = watchlist(ctx).await;

    let context = context(ctx, Some(&repo), REQUESTS, 0).await;
    let prompt = context
        .compile("Before.\n{{ m8r_prompt }}\n\nFollow these:\n{{ watchlist }}\nAfter.")
        .unwrap();

    // m8r's own part: where the agent is, and that what it prints is its report, with the
    // links to what it made.
    assert!(
        prompt.starts_with("Before.\nYou are running in m8r, a maintainer automation tool."),
        "{prompt}"
    );
    assert!(prompt.contains("Your answer is your report"), "{prompt}");
    assert!(
        prompt.contains("such as a comment or a PR/MR, put its link in your answer.\n"),
        "{prompt}"
    );
    assert!(
        prompt.contains("\n## How to use m8r's watchlist\n"),
        "{prompt}"
    );
    // Then the repo's items of the category: the one to review first, then the
    // high one. Nothing is escaped: a prompt isn't HTML.
    assert!(
        prompt.ends_with(
            "\n\nFollow these:\n\
             - item 3 (medium, review): https://git.example.com/g/p/-/merge_requests/3\n\
             - item 2 (high): https://git.example.com/g/p/-/merge_requests/2 Ship by <Friday>\n\
             After."
        ),
        "{prompt}"
    );
}

#[tokio::test]
#[serial]
async fn a_run_gets_the_items_of_its_own_repo_that_its_task_takes() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = &boot.app_context;
    let (one, two) = watchlist(ctx).await;
    let ids = "{% for item in watchlist_items %}{{ item.id }} {% endfor %}";

    // Every item of its repo: the pending review, then what's high, then the rest. No
    // other repo's.
    let all = context(ctx, Some(&one), Items::All, 0).await;
    assert_eq!(all.compile(ids).unwrap(), "3 2 4 1 ");
    assert_eq!(
        all.compile("{{ category }} of {{ repo }} ({{ repo_url }})")
            .unwrap(),
        "all of ~/git/g/p (https://git.example.com/g/p)"
    );
    let other = context(ctx, Some(&two), Items::All, 0).await;
    assert_eq!(
        other.compile("{{ repo }}:\n{{ watchlist }}").unwrap(),
        "~/git/o/r:\n- item 5 (medium): https://github.com/o/r/pull/5 Theirs"
    );

    // Or a category's.
    let issues = context(ctx, Some(&one), ISSUES, 0).await;
    assert_eq!(
        issues.compile("{{ category }}:\n{{ watchlist }}").unwrap(),
        "issues:\n\
         - item 4 (high): https://git.example.com/g/p/-/issues/4\n\
         - item 1 (medium): https://git.example.com/g/p/-/issues/1"
    );
    let requests = context(ctx, Some(&two), REQUESTS, 0).await;
    assert_eq!(requests.compile(ids).unwrap(), "5 ");
    assert_eq!(
        context(ctx, Some(&two), ISSUES, 0)
            .await
            .compile(ids)
            .unwrap(),
        ""
    );

    // The items are there to write the lines another way.
    let own = "{% for item in watchlist_items %}{{ item.id }} {{ item.priority }} \
               {{ item.category }} {{ item.action }} {{ item.url }} {{ item.note }};\
               {% endfor %}";
    assert_eq!(
        context(ctx, Some(&one), REQUESTS, 0)
            .await
            .compile(own)
            .unwrap(),
        "3 medium pull/merge requests review https://git.example.com/g/p/-/merge_requests/3 ;\
         2 high pull/merge requests  https://git.example.com/g/p/-/merge_requests/2 \
         Ship by <Friday>;"
    );

    // A task that takes no items gets none, whatever is on the watchlist. And with no
    // repo at hand, as on the page of a task that has none yet, there are none.
    let none = context(ctx, Some(&one), Items::None, 0).await;
    assert_eq!(
        none.compile("[{{ category }}] {{ watchlist }}").unwrap(),
        "[] (nothing)"
    );
    assert_eq!(none.compile(own).unwrap(), "");
    let nowhere = context(ctx, None, Items::All, 0).await;
    assert_eq!(
        nowhere
            .compile("[{{ repo }}{{ repo_url }}] {{ watchlist }}")
            .unwrap(),
        "[] (nothing)"
    );
}

#[test]
fn only_tasks_with_a_watchlist_category_get_watchlist_instructions() {
    let context = Context::default();
    let template = "{{ m8r_prompt }}\n\nRefresh the dashboard.";
    let prompt = context.compile(template).unwrap();
    assert!(prompt.starts_with("You are running in m8r"));
    assert!(prompt.contains("$M8R_ARTIFACT"));
    assert!(prompt.contains("--dashboard"));
    assert!(!prompt.contains("watchlist"));
    assert!(prompt.ends_with("\n\nRefresh the dashboard."));

    // No matching items today still leaves the agent able to add one.
    let empty = Context {
        category: Items::All.as_str().to_string(),
        ..context
    };
    let prompt = empty.compile(template).unwrap();
    assert!(prompt.contains("api/watchlist_items"));
    assert!(prompt.contains("--dashboard"));
}

#[tokio::test]
#[serial]
async fn the_action_filter_scopes_both_watchlist_formats() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = &boot.app_context;
    let (one, two) = watchlist(ctx).await;
    let ids = "[{{ action }}] {% for item in watchlist_items %}{{ item.id }}{% endfor %}";
    let all = context(ctx, Some(&one), Items::All, 2).await;
    assert_eq!(all.compile(ids).unwrap(), "[all] 32");
    assert_eq!(all.compile("{{ max_items }}").unwrap(), "2");
    for old in ["{{ action_watchlist }}", "{{ requested_watchlist }}"] {
        assert!(all.compile(old).is_err());
    }
    let review = Context::load(&ctx.db, Some(&one), REQUESTS, Some(Action::Review), 0)
        .await
        .unwrap();
    assert_eq!(review.compile(ids).unwrap(), "[review] 3");
    assert_eq!(
        review.compile("{{ watchlist }}").unwrap(),
        "- item 3 (medium, review): https://git.example.com/g/p/-/merge_requests/3"
    );
    assert!(review
        .m8r_prompt()
        .contains("&category=pull%2Fmerge+requests&action=review"));
    let done = Context::load(&ctx.db, Some(&one), REQUESTS, Some(Action::Done), 1)
        .await
        .unwrap();
    assert_eq!(done.compile(ids).unwrap(), "[] 2");
    assert!(done.m8r_prompt().contains("&action=\""));
    let other = Context::load(&ctx.db, Some(&two), Items::All, Some(Action::Review), 0)
        .await
        .unwrap();
    assert_eq!(other.compile("{{ watchlist }}").unwrap(), "(nothing)");
    assert_eq!(
        other
            .compile("{% if watchlist_items %}first{% else %}none{% endif %}")
            .unwrap(),
        "none"
    );
}

#[tokio::test]
#[serial]
async fn m8rs_part_says_how_to_change_the_watchlist_and_holds_no_secret() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = &boot.app_context;
    let (repo, _) = watchlist(ctx).await;
    let context = context(ctx, Some(&repo), Items::All, 0).await;

    let part = context.compile("{{ m8r_prompt }}").unwrap();

    assert_eq!(part, context.m8r_prompt().trim_end());
    // The address and the token are in the run's environment, by these names. The list is
    // the one of the run's own repo.
    let list = format!(
        r#"curl -sS "$M8R_URL/api/watchlist_items?repo_id={}" -H "Authorization: Bearer $M8R_TOKEN""#,
        repo.id
    );
    for request in [
        list.as_str(),
        r#"curl -sS "$M8R_URL/api/watchlist_items" -H "Authorization: Bearer $M8R_TOKEN" --json"#,
        r#"curl -sS -X PATCH "$M8R_URL/api/watchlist_items/NUMBER" -H "Authorization: Bearer $M8R_TOKEN""#,
        r#"curl -sS -X DELETE "$M8R_URL/api/watchlist_items/NUMBER" -H "Authorization: Bearer $M8R_TOKEN""#,
    ] {
        assert!(part.contains(request), "{request}: {part}");
    }
    // Give a new item a task so it survives midnight.
    assert!(
        part.contains(
            r#"--json '{"url": "URL", "action": "review", "priority": "medium", "note": "Why the developer follows it"}'"#
        ),
        "{part}"
    );
    for hint in [
        "triage (issues only)",
        "review (PRs/MRs only)",
        "work (either)",
        r#"--json '{"action": ""}'"#,
        "Leave unfinished actions for the next run.",
    ] {
        assert!(part.contains(hint), "{hint} missing from {part}");
    }
    // Whoever reads it wraps it: a paragraph is one line, and so is a command. Only the items
    // of a list follow each other with no blank line between.
    let lines: Vec<&str> = part.lines().collect();
    for pair in lines.windows(2) {
        let follows = !pair[0].is_empty() && !pair[1].is_empty();
        assert!(!follows || pair[1].starts_with("- "), "{pair:?}");
    }
    assert!(!part.contains('\\'), "{part}");
    // Nothing is left for a template to fill in.
    assert!(!part.contains("{of_repo}"), "{part}");

    // With no repo at hand, the list is the whole watchlist's.
    let nowhere = self::context(ctx, None, Items::All, 0).await;
    assert!(
        nowhere
            .m8r_prompt()
            .contains(r#"curl -sS "$M8R_URL/api/watchlist_items" -H "Authorization"#),
        "{}",
        nowhere.m8r_prompt()
    );
}

#[tokio::test]
#[serial]
async fn a_prompt_says_where_each_part_goes_or_goes_without_it() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = &boot.app_context;
    let context = context(ctx, None, Items::All, 0).await;

    assert_eq!(context.compile("Just triage.").unwrap(), "Just triage.");
    assert_eq!(context.compile("").unwrap(), "");
    // A part ends where its text does, so the prompt says what comes between two.
    assert_eq!(
        context.compile("{{ watchlist }}\n\nTriage.").unwrap(),
        "(nothing)\n\nTriage."
    );

    // A new task's prompt holds m8r's part and the watchlist, in this order.
    let starter = context.compile(STARTER).unwrap();
    assert!(starter.starts_with("You are running in m8r"), "{starter}");
    assert!(
        starter.ends_with("\n\nThe watchlist now:\n(nothing)\n\n"),
        "{starter}"
    );
}

#[tokio::test]
#[serial]
async fn a_prompt_that_does_not_compile_says_why() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = &boot.app_context;
    let context = context(ctx, None, Items::All, 0).await;

    let unknown = context.compile("{{ nope }}").unwrap_err();
    assert!(
        unknown.starts_with("The prompt doesn't compile."),
        "{unknown}"
    );
    assert!(unknown.contains("nope"), "{unknown}");
    // m8r has no text of yours for every prompt: a task's prompt is all of it.
    assert!(context.compile("{{ config_prompt }}").is_err());
}

#[tokio::test]
#[serial]
async fn every_variable_that_the_pages_name_is_one_that_compiles() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = &boot.app_context;
    let (repo, _) = watchlist(ctx).await;
    // A run that someone asked for, so each variable has something to say.
    let context = Context {
        run_prompt: "Fix the flaky test.".to_string(),
        ..context(ctx, Some(&repo), Items::All, 0).await
    };

    let names: Vec<_> = VARIABLES.iter().map(|(name, _)| *name).collect();
    assert_eq!(names[..2], ["{{ m8r_prompt }}", "{{ watchlist }}"]);
    assert!(names.contains(&"{{ max_items }}"));
    assert!(names.contains(&RUN_PROMPT));
    for (variable, meaning) in VARIABLES {
        // The loop's page text has an ellipsis for its body.
        let template = variable.replace('…', "{{ item.url }}");
        let compiled = context.compile(&template);
        assert!(compiled.is_ok(), "{variable}: {compiled:?}");
        assert!(!compiled.unwrap().is_empty(), "{variable}");
        assert!(meaning.ends_with('.'), "{variable}");
    }
}

/// What a prompt gets for a run that has `run_prompt` for its own, and nothing else.
fn asked(run_prompt: &str) -> Context {
    Context {
        run_prompt: run_prompt.to_string(),
        ..Context::default()
    }
}

#[test]
fn a_runs_own_prompt_goes_where_the_tasks_prompt_writes_it() {
    let context = asked("Fix the flaky test.\nThen say why it was flaky.");

    assert_eq!(
        context
            .compile("Do this first:\n{{ run_prompt }}\n\nThen report.")
            .unwrap(),
        "Do this first:\nFix the flaky test.\nThen say why it was flaky.\n\nThen report."
    );
    // A template can tell a run that someone asked for from one that a time started. Where
    // its part for the first kind writes the prompt, nothing is added at the end.
    let either = "{% if run_prompt %}Do only this: {{ run_prompt }}{% else %}Triage.{% endif %}";
    assert_eq!(
        context.compile(either).unwrap(),
        "Do only this: Fix the flaky test.\nThen say why it was flaky."
    );
    assert_eq!(asked("").compile(either).unwrap(), "Triage.");
    // So does a part that tests what the prompt says, and then writes it.
    for tested in [
        "{% if run_prompt is containing(pat=\"flaky\") %}Tests first. {{ run_prompt }}{% endif %}",
        "{% if run_prompt != \"review\" %}Tests first. {{ run_prompt }}{% endif %}",
    ] {
        assert_eq!(
            context.compile(tested).unwrap(),
            "Tests first. Fix the flaky test.\nThen say why it was flaky.",
            "{tested}"
        );
    }
    // The template writes it when a filter leaves the text as it was typed, when it joins
    // the text to its own, and when it keeps a part to write later.
    for (template, written) in [
        ("Asked: {{ run_prompt | trim }}", "Asked: review"),
        ("{{ run_prompt | safe }}", "review"),
        ("{{ \"Do: \" ~ run_prompt }}", "Do: review"),
        (
            "{% set task %}Please {{ run_prompt }}.{% endset %}{{ task }}",
            "Please review.",
        ),
        (
            "{{ run_prompt }} Again: {{ run_prompt }}",
            "review Again: review",
        ),
    ] {
        assert_eq!(
            asked("review").compile(template).unwrap(),
            written,
            "{template}"
        );
    }
}

#[tokio::test]
#[serial]
async fn a_runs_own_prompt_always_gets_to_the_command() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = &boot.app_context;
    let typed = "Fix the flaky test.\nThen say why it was flaky.";
    let added = |before: &str| format!("{before}\n\n{typed}");
    // In a repo that has nothing on the watchlist.
    let repo = support::repo(&ctx.db, "~/git/g/p", "https://git.example.com/g/p").await;
    let context = Context {
        run_prompt: typed.to_string(),
        ..context(ctx, Some(&repo), Items::All, 0).await
    };

    // The template names it in a part that doesn't apply this time: a condition that
    // isn't met, or a loop over nothing. So it goes at the end.
    for (template, before) in [
        (
            "Review.{% if watchlist_items %} {{ run_prompt }}{% endif %}",
            "Review.",
        ),
        (
            "Review.{% for item in watchlist_items %} {{ run_prompt }}{% endfor %}",
            "Review.",
        ),
        (
            "{% if max_items %}{{ run_prompt }}{% else %}All of them.{% endif %}",
            "All of them.",
        ),
        // It only asks whether there's one, or what's in it, and writes none of it.
        (
            "{% if run_prompt %}Someone asked.{% else %}On time.{% endif %}",
            "Someone asked.",
        ),
        (
            "{% if run_prompt is containing(pat=\"flaky\") %}Tests first.{% endif %}",
            "Tests first.",
        ),
        (
            "It has {{ run_prompt | length }} characters.",
            "It has 46 characters.",
        ),
        // It changes it: the command gets it that way, and as it was typed.
        (
            "{{ run_prompt | upper }}",
            "FIX THE FLAKY TEST.\nTHEN SAY WHY IT WAS FLAKY.",
        ),
        ("{{ run_prompt | truncate(length=7) }}", "Fix the…"),
        // It writes it after a test of how the prompt ends. m8r can't tell that it's written,
        // so the command gets it twice.
        (
            "{% if run_prompt is ending_with(pat=\"flaky.\") %}{{ run_prompt }}{% endif %}",
            "Fix the flaky test.\nThen say why it was flaky.",
        ),
    ] {
        assert_eq!(
            context.compile(template).unwrap(),
            added(before),
            "{template}"
        );
    }

    // The compiled text can hold a run's words and not its prompt: m8r's part has "review"
    // in it. The run's prompt is still added.
    let context = Context {
        run_prompt: "review".to_string(),
        ..context
    };
    let compiled = context.compile("{{ m8r_prompt }}").unwrap();
    assert!(compiled.matches("review").count() > 1, "{compiled}");
    assert!(
        compiled.ends_with("private links out of them.\n\nreview"),
        "{compiled}"
    );
    // Also when the template would write it, but not this prompt.
    let other = "{{ m8r_prompt }}{% if run_prompt != \"review\" %}{{ run_prompt }}{% endif %}";
    let compiled = context.compile(other).unwrap();
    assert!(
        compiled.ends_with("private links out of them.\n\nreview"),
        "{compiled}"
    );
    // Another value can be the same text, whole: the task's action here. That isn't the
    // run's prompt either.
    let review = Context {
        action: Some(Action::Review),
        ..context.clone()
    };
    assert_eq!(
        review.compile("Filter by {{ action }}.").unwrap(),
        "Filter by review.\n\nreview"
    );
    // A part that the template keeps and then tests reads the same in both compiles, so a
    // prompt that the template doesn't write this time is added.
    let kept = "{% set mode %}{{ action }}{% endset %}{% if mode == \"review\" %}Review the \
                changes.{% else %}{{ run_prompt }}{% endif %}";
    assert_eq!(
        review.compile(kept).unwrap(),
        "Review the changes.\n\nreview"
    );
    let ask = "{% set ask %}{{ run_prompt }}{% endset %}\
               {% if ask == \"review\" %}Checklist.{% else %}{{ ask }}{% endif %}";
    assert_eq!(review.compile(ask).unwrap(), "Checklist.\n\nreview");
    // Where the template writes it, it's there once. Also when it tests it whole first: m8r
    // can't tell that it's written then, so the command gets it twice.
    let compiled = context.compile("Now: {{ run_prompt }}.").unwrap();
    assert_eq!(compiled, "Now: review.");
    let whole = "{% if run_prompt == \"review\" %}Please {{ run_prompt }}.{% endif %}";
    assert_eq!(context.compile(whole).unwrap(), "Please review.\n\nreview");
    // A prompt that has m8r's own mark in it is written as any other.
    for marks in ["a \u{e000}b c", "ends with \u{e000}", "\u{e000}"] {
        assert_eq!(asked(marks).compile("{{ run_prompt }}").unwrap(), marks);
        let twice = asked(marks).compile("{{ run_prompt }}{{ run_prompt }}");
        assert_eq!(twice.unwrap(), marks.repeat(2));
    }
}

#[test]
fn a_runs_own_prompt_goes_at_the_end_of_a_prompt_that_does_not_name_it() {
    let context = asked("Fix the flaky test.\nThen say why it was flaky.");
    let added = "Review the open MRs.\n\nFix the flaky test.\nThen say why it was flaky.";

    // After a blank line, however the task's prompt ends.
    for template in [
        "Review the open MRs.",
        "Review the open MRs.\n",
        "Review the open MRs.\n\n\n",
    ] {
        assert_eq!(context.compile(template).unwrap(), added, "{template:?}");
    }
    // Its name as text, or in a comment, names nothing.
    assert_eq!(
        context
            .compile("Review the open MRs.{# {{ run_prompt }} goes last. #}")
            .unwrap(),
        added
    );
    assert_eq!(
        context.compile("About run_prompt.").unwrap(),
        "About run_prompt.\n\nFix the flaky test.\nThen say why it was flaky."
    );
    // A new task's prompt doesn't name it, so the run's own comes after the watchlist.
    let starter = context.compile(STARTER).unwrap();
    assert!(
        starter.ends_with(
            "\n\nThe watchlist now:\n(nothing)\n\n\
             Fix the flaky test.\nThen say why it was flaky."
        ),
        "{starter}"
    );
    // With a task's prompt that's blank, the run's own is all that the command gets.
    for blank in ["", " \n\n"] {
        assert_eq!(
            context.compile(blank).unwrap(),
            "Fix the flaky test.\nThen say why it was flaky.",
            "{blank:?}"
        );
    }
}

#[test]
fn a_runs_own_prompt_is_text_and_no_template() {
    // What someone typed is never compiled, and never escaped: a prompt isn't HTML.
    let typed = "Say what {{ watchlist }} and {% if %} do in <b>\"m8r\"</b> & why.";
    let context = asked(typed);

    assert_eq!(context.compile("{{ run_prompt }}").unwrap(), typed);
    assert_eq!(
        context.compile("Explain.").unwrap(),
        format!("Explain.\n\n{typed}")
    );
}

#[test]
fn a_run_with_no_prompt_of_its_own_gets_its_tasks_prompt_and_no_more() {
    let context = asked("");

    // Where the template names it, there's nothing.
    assert_eq!(
        context
            .compile("Do this first:\n{{ run_prompt }}\nThen report.")
            .unwrap(),
        "Do this first:\n\nThen report."
    );
    assert_eq!(
        context
            .compile("{% if run_prompt %}Someone asked.{% else %}On time.{% endif %}")
            .unwrap(),
        "On time."
    );
    // And nothing is added, or taken from the end.
    assert_eq!(
        context.compile("Review the open MRs.\n\n").unwrap(),
        "Review the open MRs.\n\n"
    );
    assert_eq!(context.compile("").unwrap(), "");
}

#[tokio::test]
#[serial]
async fn a_prompt_compiles_with_the_watchlist_and_the_runs_own_prompt() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = &boot.app_context;
    let (_, two) = watchlist(ctx).await;
    let compile = |template: &'static str, run_prompt: &'static str| {
        let repo = Some(&two);
        async move {
            prompts::compile(&ctx.db, repo, Items::All, "all", 0, template, run_prompt)
                .await
                .unwrap()
                .unwrap()
        }
    };

    let item = "- item 5 (medium): https://github.com/o/r/pull/5 Theirs";
    assert_eq!(
        compile("{{ run_prompt }}\n{{ watchlist }}", "Start with this one:").await,
        format!("Start with this one:\n{item}")
    );
    assert_eq!(
        compile("{{ watchlist }}", "Rebase it.").await,
        format!("{item}\n\nRebase it.")
    );
    assert_eq!(compile("{{ watchlist }}", "").await, item);
}
