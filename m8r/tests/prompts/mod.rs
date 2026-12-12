//! What a run's command gets on stdin.

use loco_rs::prelude::*;
use m8r::{
    app::App,
    models::{
        repos,
        schedules::Items,
        watchlist_items::{self, Category},
    },
    prompts::{Context, STARTER, VARIABLES},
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

/// What a prompt gets in `repo`, for a schedule that takes `items`, and `max_items` of them.
async fn context(
    ctx: &AppContext,
    repo: Option<&repos::Model>,
    items: Items,
    max_items: u32,
) -> Context {
    let loaded = Context::load(&ctx.db, repo, items, max_items).await;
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
async fn a_run_gets_the_items_of_its_own_repo_that_its_schedule_takes() {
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

    // A schedule that takes no items gets none, whatever is on the watchlist. And with no
    // repo at hand, as on the page of a schedule that has none yet, there are none.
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

#[tokio::test]
#[serial]
async fn items_with_an_action_are_first_and_have_a_list_of_their_own() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = &boot.app_context;
    let (one, two) = watchlist(ctx).await;
    let both = "{{ action_watchlist }}\n--\n{{ watchlist }}";
    let ids = "{% for item in action_watchlist_items %}{{ item.id }}{% endfor %}/\
               {% for item in watchlist_items %}{{ item.id }}{% endfor %}";

    let all = context(ctx, Some(&one), Items::All, 0).await;
    assert_eq!(
        all.compile(both).unwrap(),
        "- item 3 (medium, review): https://git.example.com/g/p/-/merge_requests/3\n\
         --\n\
         - item 3 (medium, review): https://git.example.com/g/p/-/merge_requests/3\n\
         - item 2 (high): https://git.example.com/g/p/-/merge_requests/2 Ship by <Friday>\n\
         - item 4 (high): https://git.example.com/g/p/-/issues/4\n\
         - item 1 (medium): https://git.example.com/g/p/-/issues/1"
    );
    assert_eq!(all.compile(ids).unwrap(), "3/3241");
    // Saved templates that ask whether there is work can still compile.
    let saved = "{{ requested_watchlist }}{% for item in requested_watchlist_items %} \
                 {{ item.requested }}{% endfor %}";
    assert_eq!(
        all.compile(saved).unwrap(),
        format!("{} true", all.compile("{{ action_watchlist }}").unwrap())
    );

    // A schedule's max items keeps the first ones, so the pending review is in. A prompt
    // can say the number, and can tell when there's none.
    let limit = "{% if max_items %}{{ max_items }} at most{% else %}all{% endif %}";
    assert_eq!(all.compile(limit).unwrap(), "all");
    assert_eq!(all.compile("{{ max_items }}").unwrap(), "0");
    let two_at_most = context(ctx, Some(&one), Items::All, 2).await;
    assert_eq!(two_at_most.compile(ids).unwrap(), "3/32");
    assert_eq!(two_at_most.compile(limit).unwrap(), "2 at most");
    let one_issue = context(ctx, Some(&one), ISSUES, 1).await;
    assert_eq!(one_issue.compile(ids).unwrap(), "/4");
    // The other repo has no actions, and a prompt can tell.
    let other = context(ctx, Some(&two), Items::All, 0).await;
    assert_eq!(
        other.compile("{{ action_watchlist }}").unwrap(),
        "(nothing)"
    );
    assert_eq!(
        other
            .compile("{% if action_watchlist_items %}first{% else %}none{% endif %}")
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
    // An item's URL says the rest, so that's all that adding one takes.
    assert!(
        part.contains(
            r#"--json '{"url": "URL", "priority": "medium", "note": "Why the developer follows it"}'"#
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

    // A new schedule's prompt holds m8r's part and the watchlist, in this order.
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
    // m8r has no text of yours for every prompt: a schedule's prompt is all of it.
    assert!(context.compile("{{ config_prompt }}").is_err());
}

#[tokio::test]
#[serial]
async fn every_variable_that_the_pages_name_is_one_that_compiles() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = &boot.app_context;
    let (repo, _) = watchlist(ctx).await;
    let context = context(ctx, Some(&repo), Items::All, 0).await;

    let names: Vec<_> = VARIABLES.iter().map(|(name, _)| *name).collect();
    assert_eq!(names[..2], ["{{ m8r_prompt }}", "{{ watchlist }}"]);
    assert!(names.contains(&"{{ max_items }}"));
    for (variable, meaning) in VARIABLES {
        // The loop's page text has an ellipsis for its body.
        let template = variable.replace('…', "{{ item.url }}");
        let compiled = context.compile(&template);
        assert!(compiled.is_ok(), "{variable}: {compiled:?}");
        assert!(!compiled.unwrap().is_empty(), "{variable}");
        assert!(meaning.ends_with('.'), "{variable}");
    }
}
