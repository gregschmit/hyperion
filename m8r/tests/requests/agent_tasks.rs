use loco_rs::{prelude::*, testing::prelude::request};
use m8r::{
    app::App,
    models::{agent_task_runs, agent_tasks, repos, settings as record},
};
use serial_test::serial;

use crate::support::{self, location, share_path, signed_in, token, watch, Sandbox, REQUESTS};

/// How many repos are checked in the form on `page` that starts with the field `first`. The
/// page of a saved task has two forms with repos: the task's own, and the one of "Run".
fn checked_in(page: &str, first: &str) -> usize {
    let form = page.split_once(first).unwrap().1;
    let form = form.split_once("</form>").unwrap().0;
    let checked = |line: &&str| line.contains(r#"name="repos""#) && line.contains(" checked>");
    form.lines().filter(checked).count()
}

/// How many of a task's form's repos are checked.
fn checked_repos(page: &str) -> usize {
    checked_in(page, r#"<label for="name">"#)
}

fn here() -> String {
    std::env::current_dir()
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

#[tokio::test]
#[serial]
async fn tasks_are_added_changed_run_and_removed() {
    signed_in(|request, ctx| async move {
        let here: &'static str = Box::leak(here().into_boxed_str());
        let page = request.get("/agent_tasks").await.text();
        assert!(page.contains(r#"colspan="6" class="muted">No tasks."#), "{page}");
        // What's missing is in the alert, on every page.
        assert!(
            page.contains(
                r#"<strong><a href="/agent_tasks/new">tasks</a>:</strong> There&#39;s no task, so nothing runs."#
            ),
            "{page}"
        );

        // A task is an agent's, and m8r has none yet.
        let page = request.get("/agent_tasks/new").await.text();
        assert!(
            page.contains(r#"<option value="">m8r has no agent yet</option>"#),
            "{page}"
        );
        let agent = support::agent(&ctx.db).await;
        let other = support::agent_that_runs(&ctx.db, "cat").await;
        assert_eq!((agent.id, other.id), (1, 2));

        // The form starts with the default agent and with every item, and its prompt with
        // the git items. m8r has no repo yet, and the form says where to add one.
        let page = request.get("/agent_tasks/new").await.text();
        // A field goes by the name of its column.
        for label in [
            r#"<label for="name">Name "#,
            r#"<label for="category">Category "#,
            r#"<label for="action">Action "#,
            r#"<label for="max_items">Max items "#,
            r#"<label for="schedule">Schedule "#,
            r#"<label for="enabled">Enabled "#,
            r#"<label for="agent_id">Agent "#,
            r#"<label for="prompt">Prompt "#,
        ] {
            assert!(page.contains(label), "{label}: {page}");
        }
        for option in [
            r#"<option value="1" selected>claude</option>"#,
            r#"<option value="2">runs cat</option>"#,
        ] {
            assert!(page.contains(option), "{option}: {page}");
        }
        for option in [
            r#"<option data-actions="" value="">none</option>"#,
            r#"<option data-actions=",triage,review,work" value="all" selected>all</option>"#,
            r#"<option data-actions=",triage,work" value="issues">issues</option>"#,
            r#"<option data-actions=",review,work" value="pull/merge requests">pull/merge requests</option>"#,
        ] {
            assert!(page.contains(option), "{option}: {page}");
        }
        assert!(
            page.contains(r#"name="max_items" value="0" min="0" step="1">"#),
            "{page}"
        );
        // A new task is enabled.
        assert!(
            page.contains(r#"name="enabled" value="true" checked>"#),
            "{page}"
        );
        assert!(
            page.contains(
                "<textarea id=\"prompt\" name=\"prompt\" rows=\"14\">The git items now:\n\
                 {{ git_items }}"
            ),
            "{page}"
        );
        assert!(
            page.contains(r#"m8r has no repos yet. <a href="/repos">Add one</a> first."#),
            "{page}"
        );

        let triage = |repo: &'static str, schedule: &'static str, agent_id: &'static str| {
            [
                ("name", "triage"),
                ("category", ""),
                ("max_items", "10"),
                ("repos", repo),
                ("schedule", schedule),
                ("agent_id", agent_id),
                ("prompt", "Triage the new issues."),
                ("enabled", "true"),
            ]
        };
        // A clone that's there is no repo until it's one of m8r's.
        let res = request
            .post("/agent_tasks")
            .form(&triage(here, "0 6 * * 1-5", "1"))
            .await;
        assert_eq!(res.status_code(), 200);
        let page = res.text();
        assert!(
            page.contains("isn&#39;t one of m8r&#39;s repos. Add it to the repos first."),
            "{page}"
        );
        // What was typed is still there.
        assert!(
            page.contains(">Triage the new issues.</textarea>"),
            "{page}"
        );
        assert!(page.contains(r#"name="name" value="triage""#), "{page}");

        // With the repo, the form has a checkbox for it.
        support::repo(&ctx.db, here, "").await;
        let page = request.get("/agent_tasks/new").await.text();
        let checkbox = format!(r#"<input type="checkbox" name="repos" value="{here}">"#);
        assert!(page.contains(&checkbox), "{page}");
        let res = request
            .post("/agent_tasks")
            .form(&triage(here, "0 6 * * 1-5", "1"))
            .await;
        assert_eq!(location(&res), "/agent_tasks");
        // The list shows cron, with the time in words on hover.
        let page = request.get("/agent_tasks").await.text();
        assert!(
            page.contains(r#"<a href="/agent_tasks/1">triage</a>"#),
            "{page}"
        );
        assert!(
            page.contains(r#"<code title="every weekday at 06:00">0 6 * * 1-5</code>"#),
            "{page}"
        );
        assert!(!page.contains("<th>Next</th>"), "{page}");
        assert!(page.contains(r#"<small class="next">Next "#), "{page}");
        assert!(page.contains(r#"<span class="muted">none</span>"#), "{page}");
        assert!(!page.contains("<small>action:"), "{page}");
        assert!(!page.contains("<small>max items:"), "{page}");
        assert!(!page.contains("<td>10</td>"), "{page}");

        // A prompt can still use max_items with no git items.
        let page = request.get("/agent_tasks/1").await.text();
        assert!(page.contains(r#"<option data-actions="" value="" selected>none</option>"#), "{page}");
        assert!(page.contains(r#"name="max_items" value="10""#), "{page}");

        let res = request
            .post("/agent_tasks/1")
            .form(&[
                ("name", "docs"),
                ("category", REQUESTS),
                ("action", "review"),
                ("max_items", "50"),
                ("repos", here),
                ("schedule", "every 12 hours"),
                ("agent_id", "2"),
                ("prompt", "{{ git_items }}"),
                ("enabled", "true"),
            ])
            .await;
        assert_eq!(location(&res), "/agent_tasks/1");
        let (task, repos) = agent_tasks::Model::find(&ctx.db, 1).await.unwrap();
        assert_eq!(
            (
                task.name.as_str(),
                task.category.as_str(),
                task.max_items(),
                task.schedule.as_str(),
                task.agent_id,
                task.prompt.as_str(),
            ),
            (
                "docs",
                REQUESTS,
                50,
                "every 12 hours from 00:00 to 23:59",
                2,
                "{{ git_items }}",
            )
        );
        assert_eq!(repos[0].path, here);
        let page = request.get("/agent_tasks/1").await.text();
        assert!(page.contains("<h1>docs</h1>"), "{page}");
        assert!(page.contains(r#"<option value="review" selected>review</option>"#));
        assert!(
            page.contains(r#"<option value="2" selected>runs cat</option>"#),
            "{page}"
        );
        // Its runs have a list of their own, which its page links.
        assert!(page.contains(r#"<a href="/agent_task_runs?agent_task_id=1">Runs</a>"#), "{page}");
        assert!(
            page.contains(r#"<option data-actions=",review,work" value="pull/merge requests" selected>"#),
            "{page}"
        );
        assert!(page.contains(r#"name="max_items" value="50""#), "{page}");
        let checked = format!(r#"<input type="checkbox" name="repos" value="{here}" checked>"#);
        assert!(page.contains(&checked), "{page}");
        let page = request.get("/agent_tasks").await.text();
        assert!(
            page.contains("<th>Category</th><th>Agent and repos</th><th>Schedule</th>"),
            "{page}"
        );
        assert!(page.contains(r#"<a href="/agents/2">runs cat</a>"#), "{page}");
        assert!(
            page.contains(r#"action="/agent_task_runs"><input type="hidden" name="agent_task_id" value="1"><button>Runs</button>"#),
            "{page}"
        );
        assert!(
            page.contains("pull/merge requests<br><small>action: review</small>"),
            "{page}"
        );
        assert!(page.contains("<small>max items: 50</small>"), "{page}");

        // The list says whether a task is enabled, and turns it off and on. Off, it has no
        // next time, and its form says so too.
        assert!(
            page.contains("<th>Name</th><th>Enabled</th><th>Category</th>"),
            "{page}"
        );
        assert!(
            page.contains(r#"<td data-label="Enabled">yes</td>"#),
            "{page}"
        );
        assert!(
            page.contains(r#"action="/agent_tasks/1/disable"><button>Disable</button>"#),
            "{page}"
        );
        let res = request.post("/agent_tasks/1/disable").await;
        assert_eq!(location(&res), "/agent_tasks");
        let page = request.get("/agent_tasks").await.text();
        assert!(
            page.contains(
                r#"<td data-label="Enabled"><span class="status queued">no</span></td>"#
            ),
            "{page}"
        );
        assert!(!page.contains(r#"<small class="next">"#), "{page}");
        assert!(page.contains(">0 */12 * * *</code>"), "{page}");
        assert!(
            page.contains(
                r#"action="/agent_tasks/1/enable"><button class="primary">Enable</button>"#
            ),
            "{page}"
        );
        let page = request.get("/agent_tasks/1").await.text();
        assert!(page.contains(r#"name="enabled" value="true">"#), "{page}");
        let res = request.post("/agent_tasks/1/enable").await;
        assert_eq!(location(&res), "/agent_tasks");
        let page = request.get("/agent_tasks/1").await.text();
        assert!(
            page.contains(r#"name="enabled" value="true" checked>"#),
            "{page}"
        );
        assert_eq!(
            request.post("/agent_tasks/9/disable").await.status_code(),
            404
        );

        // A time that m8r can't read: hron says where it went wrong.
        let review = |schedule: &'static str, agent_id: &'static str, category: &'static str| {
            [
                ("name", "review"),
                ("category", category),
                ("max_items", "0"),
                ("repos", here),
                ("schedule", schedule),
                ("agent_id", agent_id),
                ("prompt", ""),
                ("enabled", "true"),
            ]
        };
        let res = request
            .post("/agent_tasks/1")
            .form(&review("every day at 6am", "2", REQUESTS))
            .await;
        assert_eq!(res.status_code(), 200);
        let page = res.text();
        assert!(page.contains("unknown keyword &#39;am&#39;"), "{page}");
        // A task has an agent, and it takes all the items, a category's, or none.
        for no_agent in [" ", "9"] {
            let res = request
                .post("/agent_tasks/1")
                .form(&review("every day at 6:00", no_agent, REQUESTS))
                .await;
            let page = res.text();
            assert!(page.contains("Choose the task&#39;s agent."), "{page}");
        }
        let res = request
            .post("/agent_tasks/1")
            .form(&review("every day at 6:00", "2", "Epic"))
            .await;
        let page = res.text();
        assert!(
            page.contains("A task&#39;s category is all, issues or pull/merge requests"),
            "{page}"
        );
        // Its max items is a number, and it runs in a repo.
        let mut many = review("every day at 6:00", "2", REQUESTS);
        many[2] = ("max_items", "many");
        let res = request.post("/agent_tasks/1").form(&many).await;
        assert_eq!(res.status_code(), 200);
        let page = res.text();
        assert!(
            page.contains("Max items is a whole number: 0 for all of them."),
            "{page}"
        );
        let nowhere: Vec<_> = review("every day at 6:00", "2", REQUESTS)
            .into_iter()
            .filter(|(field, _)| *field != "repos")
            .collect();
        let res = request.post("/agent_tasks/1").form(&nowhere).await;
        let page = res.text();
        assert!(
            page.contains("Say which repos the task runs in."),
            "{page}"
        );
        // A name is one task's.
        let res = request
            .post("/agent_tasks")
            .form(&review("every day at 6:00", "2", REQUESTS))
            .await;
        assert_eq!(location(&res), "/agent_tasks");
        let mut same = review("every day at 6:00", "2", REQUESTS);
        same[0] = ("name", "docs");
        let res = request.post("/agent_tasks/2").form(&same).await;
        let page = res.text();
        assert!(
            page.contains("There&#39;s already a task &quot;docs&quot;."),
            "{page}"
        );
        assert_eq!(request.post("/agent_tasks/2/remove").await.status_code(), 303);

        // "Run", with nothing typed, queues the task's run and goes to its page. The task's
        // runs list it, with the command that m8r wrote from its agent.
        let run = [("prompt", ""), ("repos", here)];
        let res = request.post("/agent_tasks/1/run").form(&run).await;
        assert_eq!(location(&res), "/agent_task_runs/1");
        let queued = agent_task_runs::Model::next(&ctx.db).await.unwrap().unwrap();
        assert_eq!((queued.agent_task_id, queued.prompt.as_str()), (1, ""));
        assert_eq!(
            (
                queued.name.as_str(),
                queued.repo.as_str(),
                queued.command.as_str()
            ),
            ("docs", here, support::line_of("cat").as_str())
        );
        let page = request.get("/agent_task_runs?agent_task_id=1").await.text();
        assert!(
            page.contains(r#"<option value="1" selected>docs</option>"#),
            "{page}"
        );
        assert!(
            page.contains(r#"<td class="run-id"><a href="/agent_task_runs/1">1</a></td>"#),
            "{page}"
        );
        // The list names the task's agent. The run's page has the command that ran.
        assert!(
            page.contains(r#"<a href="/agents/2">runs cat</a><br>"#),
            "{page}"
        );
        assert!(!page.contains("--dangerously-skip-permissions"), "{page}");
        assert_eq!(request.get("/agent_task_runs?agent_task_id=9").await.status_code(), 404);

        // That run starts, and "Run" queues another one behind it.
        let started = support::start(&ctx.db, queued, "p").await;
        request.post("/agent_tasks/1/run").form(&run).await;
        let waiting = agent_task_runs::Model::next(&ctx.db).await.unwrap().unwrap();
        assert_ne!(waiting.id, started.id);

        // A task with a run in progress stays, and its page says why.
        let res = request.post("/agent_tasks/1/remove").await;
        assert_eq!(res.status_code(), 200);
        let page = res.text();
        assert!(
            page.contains(
                "A run of &quot;docs&quot; is in progress. Remove the task when the run is over."
            ),
            "{page}"
        );
        let over = started.clone().into_active_model();
        let over = over.finished(&ctx.db, agent_task_runs::Status::Done, "fine".to_string(), String::new());
        over.await.unwrap();

        // A task that's removed takes all its runs with it: the one that waits, and its
        // history.
        assert_eq!(request.post("/agent_tasks/1/remove").await.status_code(), 303);
        assert!(agent_tasks::Model::list(&ctx.db).await.unwrap().is_empty());
        let res = request.post("/agent_tasks/1/run").form(&run).await;
        assert_eq!(res.status_code(), 404);
        assert_eq!(request.get("/agent_tasks/1/run").await.status_code(), 404);
        for run in [&waiting, &started] {
            assert!(agent_task_runs::Model::find(&ctx.db, run.id).await.is_err());
        }
        assert_eq!(request.get("/agent_task_runs/1").await.status_code(), 404);
        assert_eq!(request.get("/agent_task_runs?agent_task_id=1").await.status_code(), 404);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_tasks_page_says_what_a_prompt_can_use_and_shows_it_compiled() {
    signed_in(|request, ctx| async move {
        let here = here();
        // The clone that the tests run in has an issue and a PR, and another repo has an MR.
        support::repo(&ctx.db, &here, "https://github.com/o/r").await;
        watch(&ctx, "https://github.com/o/r/issues/1").await;
        watch(&ctx, "https://github.com/o/r/pull/2").await;
        watch(&ctx, "https://git.example.com/g/p/-/merge_requests/3").await;
        // The default agent has no prompt of its own. Another one has m8r's part.
        support::agent(&ctx.db).await;
        let with_m8r = m8r::models::agents::Params {
            name: "with m8r's part".to_string(),
            tool: "claude".to_string(),
            prompt: "{{ m8r_prompt }}".to_string(),
            ..m8r::models::agents::Params::default()
        };
        let with_m8r = m8r::models::agents::Model::create(&ctx.db, &with_m8r).await;
        let with_m8r = with_m8r.unwrap().unwrap();

        // The variables are on the page, where the prompt is written.
        let page = request.get("/agent_tasks/new").await.text();
        for variable in [
            "{{ m8r_prompt }}",
            "{{ git_items }}",
            "{{ run_prompt }}",
            "{{ action }}",
            "{{ repo }}",
            "{{ repo_url }}",
            "{{ category }}",
            "{{ max_items }}",
            "{% for item in git_item_rows %}",
        ] {
            assert!(
                page.contains(&format!("<code>{variable}")),
                "{variable}: {page}"
            );
        }
        // And the starting prompt shows compiled: the git items. With no repo chosen yet, it
        // gets no items.
        assert!(
            page.contains("With no repo chosen, it gets no items."),
            "{page}"
        );
        assert!(
            page.contains("<pre>The git items now:\n(nothing)"),
            "{page}"
        );

        // A task gets the items of its repo, and of its category if it names one.
        let form = |name: &'static str, category: &'static str, prompt: &'static str| {
            [
                ("name", name.to_string()),
                ("category", category.to_string()),
                ("max_items", "0".to_string()),
                ("repos", here.clone()),
                ("schedule", "every day at 9:00".to_string()),
                ("agent_id", "1".to_string()),
                ("prompt", prompt.to_string()),
                ("enabled", "true".to_string()),
            ]
        };
        let res = request
            .post("/agent_tasks")
            .form(&form(
                "review",
                REQUESTS,
                "Review the {{ category }} of {{ repo_url }}:\n{{ git_items }}",
            ))
            .await;
        assert_eq!(location(&res), "/agent_tasks");
        // The prompt doesn't say where a run's own prompt goes, so that goes at the end, after
        // a blank line. The variable's name stands for it.
        let page = request.get("/agent_tasks/1").await.text();
        assert!(
            page.contains(
                "<pre>Review the pull/merge requests of https://github.com/o/r:\n\
                 - item 2 (medium): https://github.com/o/r/pull/2\n\n\
                 {{ run_prompt }}</pre>"
            ),
            "{page}"
        );
        // The page says whose items those are, and what the name stands for.
        let whose = format!(
            r#"as a run would get them now in
  <span class="mono">{here}</span>"#
        );
        assert!(page.contains(&whose), "{page}");
        assert!(
            page.contains(
                "<code>{{ run_prompt }}</code> stands for a run's own prompt, where it goes. A \
                 run that has\n  none gets nothing there, or the part that the prompt keeps for \
                 such a run."
            ),
            "{page}"
        );

        // A prompt says where the run's own goes, and the page shows it there.
        let res = request
            .post("/agent_tasks/1")
            .form(&form(
                "review",
                REQUESTS,
                "First: {{ run_prompt }}\nThen review:\n{{ git_items }}",
            ))
            .await;
        assert_eq!(location(&res), "/agent_tasks/1");
        let page = request.get("/agent_tasks/1").await.text();
        assert!(
            page.contains(
                "<pre>First: {{ run_prompt }}\nThen review:\n\
                 - item 2 (medium): https://github.com/o/r/pull/2</pre>"
            ),
            "{page}"
        );

        // A prompt that doesn't compile isn't saved, and Tera says why.
        let res = request
            .post("/agent_tasks/1")
            .form(&form("review", REQUESTS, "{{ git_items"))
            .await;
        assert_eq!(res.status_code(), 200);
        let page = res.text();
        assert!(page.contains("The prompt doesn&#39;t compile."), "{page}");
        let (kept, _) = agent_tasks::Model::find(&ctx.db, 1).await.unwrap();
        assert!(kept.prompt.starts_with("First: "));
        // Neither is one that compiles only for a run with no prompt of its own.
        let res = request
            .post("/agent_tasks/1")
            .form(&form(
                "review",
                REQUESTS,
                "{% if run_prompt %}{{ nope }}{% endif %}",
            ))
            .await;
        let page = res.text();
        assert!(page.contains("The prompt doesn&#39;t compile."), "{page}");
        assert!(page.contains("Variable `nope` is not defined"), "{page}");

        // A blank prompt is fine: the command may need none. A run's own prompt is then all
        // that the command gets.
        let res = request
            .post("/agent_tasks/1")
            .form(&form("changelog", "", ""))
            .await;
        assert_eq!(location(&res), "/agent_tasks/1");
        let page = request.get("/agent_tasks/1").await.text();
        assert!(page.contains("<pre>{{ run_prompt }}</pre>"), "{page}");
        // A prompt can test the run's own and write none of it. The run's own still gets
        // to the command: the page shows it at the end.
        let res = request
            .post("/agent_tasks/1")
            .form(&form(
                "changelog",
                "",
                "{% if run_prompt %}Do only this.{% else %}Update the changelog.{% endif %}",
            ))
            .await;
        assert_eq!(location(&res), "/agent_tasks/1");
        let page = request.get("/agent_tasks/1").await.text();
        assert!(
            page.contains("<pre>Do only this.\n\n{{ run_prompt }}</pre>"),
            "{page}"
        );

        // The agent's prompt comes first. With an agent that has m8r's part, the page shows
        // that compiled, and then the task's own.
        let moved = agent_tasks::Changes {
            agent_id: Some(with_m8r.id),
            ..agent_tasks::Changes::default()
        };
        let moved = agent_tasks::Model::change(&ctx.db, 1, moved).await;
        moved.unwrap().unwrap();
        let page = request.get("/agent_tasks/1").await.text();
        assert!(
            page.contains("<pre>You are running in m8r, a maintainer automation tool."),
            "{page}"
        );
        assert!(page.contains("\n\n## Artifacts\n"), "{page}");
        assert!(
            page.contains("\n\nDo only this.\n\n{{ run_prompt }}</pre>"),
            "{page}"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn cron_keeps_the_time_zone_and_falls_back_to_words_for_other_times() {
    signed_in(|request, ctx| async move {
        let path = std::env::current_dir().unwrap();
        let mut params = support::task_params(&path, "");
        params.schedule = "every weekday at 09:00, 11:00, 13:00, 15:00, 17:00\n\
                       every day at 20:00 in America/New_York\n\
                       every 2 weeks on monday at 09:00"
            .into();
        support::task(&ctx, &params).await;

        let page = request.get("/agent_tasks").await.text();
        assert!(page.contains(">0 9-17/2 * * 1-5</code>"), "{page}");
        assert!(
            page.contains(">0 20 * * *</code> <small>America/New_York</small>"),
            "{page}"
        );
        assert!(
            page.contains("<div>every 2 weeks on monday at 09:00</div>"),
            "{page}"
        );
        assert!(!page.contains("m8r can't read this time"), "{page}");
        assert!(page.contains(r#"<small class="next">Next "#), "{page}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_task_whose_time_cannot_be_read_says_so() {
    use loco_rs::prelude::*;

    signed_in(|request, ctx| async move {
        // From before m8r read times in words: a cron expression that hron has no words for.
        let mut old = agent_tasks::ActiveModel::new();
        old.name = Set("triage".to_string());
        old.schedule = Set("*/7 * * * *".to_string());
        old.agent_id = Set(support::agent(&ctx.db).await.id);
        old.insert(&ctx.db).await.unwrap();

        let page = request.get("/agent_tasks").await.text();
        assert!(page.contains("<div>*/7 * * * *</div>"), "{page}");
        assert!(page.contains("m8r can't read this time"), "{page}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_task_takes_several_repos_and_several_times() {
    signed_in(|request, ctx| async move {
        let here = here();
        let (src, tests) = (format!("{here}/src"), format!("{here}/tests"));
        for path in [&src, &tests, &format!("{here}/migration")] {
            support::repo(&ctx.db, path, "").await;
        }
        let agent = support::agent_that_runs(&ctx.db, "cat").await;
        assert_eq!(agent.id, 2);
        // The form has a checkbox for each repo, and a box for the times.
        let page = request.get("/agent_tasks/new").await.text();
        assert_eq!(
            page.matches(r#"<input type="checkbox" name="repos""#)
                .count(),
            3
        );
        assert!(
            page.contains(r#"<textarea id="schedule" name="schedule" rows="3""#),
            "{page}"
        );

        // A checked box sends its repo. The times are one to a line, and a browser ends a
        // line with a return too.
        let form = |repos: &[&String], schedule: &'static str| {
            let mut form = vec![
                ("name", "triage".to_string()),
                ("category", String::new()),
                ("max_items", "0".to_string()),
                ("schedule", schedule.to_string()),
                ("agent_id", "2".to_string()),
                ("prompt", String::new()),
                ("enabled", "true".to_string()),
            ];
            form.extend(repos.iter().map(|repo| ("repos", (*repo).clone())));
            form
        };
        let res = request
            .post("/agent_tasks")
            .form(&form(
                &[&tests, &src],
                "every weekday at 6:00\r\n0 12 * * 6",
            ))
            .await;
        assert_eq!(location(&res), "/agent_tasks");

        // The list shows the agent, each repo and each time.
        let page = request.get("/agent_tasks").await.text();
        assert!(
            page.contains(&format!(
                "<td class=\"task-repos\" data-label=\"Agent and repos\">\
                 <a href=\"/agents/2\">runs cat</a><br><span class=\"mono\">{src}</span>\
                 <br><span class=\"mono\">{tests}</span></td>"
            )),
            "{page}"
        );
        let times = page.split_once(r#"<td class="task-times" data-label="Schedule">"#);
        let times = times.unwrap().1;
        let cell = times.split_once("</td>").unwrap().0;
        assert!(cell.contains(">0 6 * * 1-5</code></div>"), "{cell}");
        assert!(cell.contains(">0 12 * * 6</code></div>"), "{cell}");
        assert_eq!(cell.matches(r#"<small class="next">"#).count(), 1);
        // And the form shows them again: its two repos are checked, and the third isn't.
        let page = request.get("/agent_tasks/1").await.text();
        for repo in [&src, &tests] {
            let checked = format!(r#"name="repos" value="{repo}" checked>"#);
            assert!(page.contains(&checked), "{page}");
        }
        assert_eq!(checked_repos(&page), 2, "{page}");
        assert!(
            page.contains("\">every weekday at 06:00\nevery saturday at 12:00</textarea>"),
            "{page}"
        );

        // A line that m8r can't read: nothing is saved, and what was typed is still there.
        let res = request
            .post("/agent_tasks/1")
            .form(&form(&[&src], "every day at 9:00\r\nwhenever"))
            .await;
        assert_eq!(res.status_code(), 200);
        let page = res.text();
        assert!(page.contains("  whenever\n"), "{page}");
        assert!(
            page.contains("\">every day at 9:00\r\nwhenever</textarea>"),
            "{page}"
        );
        assert_eq!(checked_repos(&page), 1, "{page}");
        let (_, kept) = agent_tasks::Model::find(&ctx.db, 1).await.unwrap();
        assert_eq!(kept.len(), 2);

        // "Run" queues a run in each repo that's checked, and goes to a list of those runs.
        let run = [("prompt", ""), ("repos", &src), ("repos", &tests)];
        let res = request.post("/agent_tasks/1/run").form(&run).await;
        assert_eq!(location(&res), "/agent_task_runs?agent_task_id=1&id=1,2");
        let queued = agent_task_runs::Model::next_batch(&ctx.db).await.unwrap();
        let repos: Vec<_> = queued.iter().map(|run| run.repo.as_str()).collect();
        assert_eq!(repos, [src.as_str(), tests.as_str()]);
        let page = request
            .get("/agent_task_runs?agent_task_id=1&id=1,2")
            .await
            .text();
        for repo in [&src, &tests] {
            let run = format!(
                r#"<td class="run-repo"><a href="/agents/2">runs cat</a><br><span class="mono">{repo}</span></td>"#
            );
            assert!(page.contains(&run), "{page}");
        }
        assert_eq!(page.matches(r#"<td class="run-id">"#).count(), 2, "{page}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_task_with_no_times_says_that_it_runs_only_when_asked() {
    signed_in(|request, ctx| async move {
        let here = here();
        support::repo(&ctx.db, &here, "").await;
        support::agent(&ctx.db).await;
        // The form asks for no time: its box may stay blank.
        let page = request.get("/agent_tasks/new").await.text();
        assert!(
            page.contains(
                r#"name="schedule" rows="3" placeholder="every weekday at 06:00"></textarea>"#
            ),
            "{page}"
        );
        assert!(
            page.contains("Blank: the\n    task runs only when asked."),
            "{page}"
        );
        let res = request
            .post("/agent_tasks")
            .form(&[
                ("name", "deploy"),
                ("category", ""),
                ("max_items", "0"),
                ("repos", here.as_str()),
                ("schedule", " \r\n"),
                ("agent_id", "1"),
                ("prompt", ""),
                ("enabled", "true"),
            ])
            .await;
        assert_eq!(location(&res), "/agent_tasks");

        // The list says so where its times would be, and has no next time for it. It's
        // enabled all the same: that's about its times, and it has none.
        let page = request.get("/agent_tasks").await.text();
        let times = page.split_once(r#"<td class="task-times" data-label="Schedule">"#);
        let cell = times.unwrap().1.split_once("</td>").unwrap().0;
        assert_eq!(cell.trim(), r#"<span class="muted">only when asked</span>"#);
        assert!(
            page.contains(r#"<td data-label="Enabled">yes</td>"#),
            "{page}"
        );

        // "Run" asks, and its run waits for the next tick.
        let run = [("prompt", ""), ("repos", here.as_str())];
        let res = request.post("/agent_tasks/1/run").form(&run).await;
        assert_eq!(location(&res), "/agent_task_runs/1");
        let queued = agent_task_runs::Model::next(&ctx.db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (queued.name.as_str(), queued.status.as_str()),
            ("deploy", "queued")
        );
    })
    .await;
}

/// The dialog on `page` that holds what "Run" asks of task `id`.
fn run_dialog(page: &str, id: i64) -> &str {
    let start = format!(r#"<dialog id="run-{id}" class="run" aria-labelledby="run-title-{id}">"#);
    let rest = page.split_once(&start).unwrap().1;
    rest.split_once("</dialog>").unwrap().0
}

#[tokio::test]
#[serial]
async fn run_asks_first_for_the_runs_own_prompt_and_for_its_repos() {
    signed_in(|request, ctx| async move {
        let here = here();
        let (src, tests) = (format!("{here}/src"), format!("{here}/tests"));
        // A task with times, in two repos. Then one with none, in one repo, for the work
        // that someone asks for.
        let timed = agent_tasks::Params {
            name: "changelog".to_string(),
            repos: format!("{src}\n{tests}").as_str().into(),
            ..support::task_params(std::path::Path::new(&src), "Update the changelog.")
        };
        support::task(&ctx, &timed).await;
        let untimed = agent_tasks::Params {
            name: "investigate".to_string(),
            schedule: "".into(),
            ..support::task_params(std::path::Path::new(&src), "{{ m8r_prompt }}")
        };
        support::task(&ctx, &untimed).await;

        // The list has the task with no times first, though the other one is older, and its
        // name comes first: someone must ask for that task's runs, so it's the one to find.
        let page = request.get("/agent_tasks").await.text();
        let at = |link: &str| page.find(link).unwrap();
        assert!(
            at(r#"<a href="/agent_tasks/2">investigate</a>"#) < at(r#"<a href="/agent_tasks/1">changelog</a>"#),
            "{page}"
        );
        assert!(page.contains("The tasks with no schedule come\n  first."), "{page}");

        // "Run" goes to its form. The page has that form in a dialog for each task, and its
        // script opens the dialog in place of the visit.
        for id in [1, 2] {
            let button = format!(
                r#"<form method="get" action="/agent_tasks/{id}/run" data-dialog="run-{id}"><button>Run</button></form>"#
            );
            assert!(page.contains(&button), "{page}");
        }
        assert_eq!(page.matches("<dialog ").count(), 2, "{page}");
        assert!(page.contains("dialog.showModal();"), "{page}");
        let asks = run_dialog(&page, 2);
        for part in [
            r#"<h2 id="run-title-2">Run investigate</h2>"#,
            r#"<form class="run" method="post" action="/agent_tasks/2/run">"#,
            // The field goes by the name of its column.
            r#"<label for="run-prompt-2">Prompt <small>"#,
            r#"<textarea id="run-prompt-2" name="prompt" rows="8" autofocus></textarea>"#,
            r#"<button class="primary">Start</button>"#,
            // Cancel closes the dialog, and sends nothing.
            r#"<button formmethod="dialog" formnovalidate>Cancel</button>"#,
        ] {
            assert!(asks.contains(part), "{part}: {asks}");
        }
        // One repo is no choice: the form sends it.
        let only = format!(r#"<input type="hidden" name="repos" value="{src}">"#);
        assert!(asks.contains(&only), "{asks}");
        assert!(!asks.contains(r#"type="checkbox""#), "{asks}");
        // Two repos have a box each, checked at first.
        let asks = run_dialog(&page, 1);
        for repo in [&src, &tests] {
            let checked =
                format!(r#"<input type="checkbox" name="repos" value="{repo}" checked>"#);
            assert!(asks.contains(&checked), "{asks}");
        }
        assert!(!asks.contains(r#"type="hidden""#), "{asks}");

        // Where no script runs, the button's visit shows the same form as a page of its own.
        let page = request.get("/agent_tasks/1/run").await.text();
        for part in [
            "<title>Run changelog · m8r</title>",
            "<h1>Run changelog</h1>",
            r#"<a href="/agent_tasks" aria-current="page">Tasks</a>"#,
            r#"<form class="run" method="post" action="/agent_tasks/1/run">"#,
            r#"<label for="run-prompt-1">Prompt <small>"#,
            r#"<textarea id="run-prompt-1" name="prompt" rows="8" autofocus></textarea>"#,
            r#"<button class="primary">Start</button>"#,
            r#"<a href="/agent_tasks">Cancel</a>"#,
        ] {
            assert!(page.contains(part), "{part}: {page}");
        }
        assert_eq!(checked_in(&page, r#"<label for="run-prompt-1">"#), 2);
        assert!(!page.contains("<dialog"), "{page}");
        assert!(!page.contains(r#"class="problem""#), "{page}");

        // A task's own page has "Run" too, with the dialog. A new task has nothing to run.
        let page = request.get("/agent_tasks/1").await.text();
        let button =
            r#"<form class="row" method="get" action="/agent_tasks/1/run" data-dialog="run-1">"#;
        assert!(page.contains(button), "{page}");
        assert!(page.contains("dialog.showModal();"), "{page}");
        let asks = run_dialog(&page, 1);
        assert!(
            asks.contains(r#"<form class="run" method="post" action="/agent_tasks/1/run">"#),
            "{asks}"
        );
        assert_eq!(checked_in(&page, r#"<label for="run-prompt-1">"#), 2);
        assert_eq!(checked_repos(&page), 2);
        let page = request.get("/agent_tasks/new").await.text();
        assert!(!page.contains("<dialog") && !page.contains("data-dialog"), "{page}");

        // Start, with what to do this time. One run: the browser goes to its page, which
        // says that m8r accepted it, and shows what was typed.
        let typed = "Find out why the <login> test is flaky.\r\nDon't fix it yet.";
        let run = [("prompt", typed), ("repos", src.as_str())];
        let res = request.post("/agent_tasks/2/run").form(&run).await;
        assert_eq!(res.status_code(), 303);
        assert_eq!(location(&res), "/agent_task_runs/1");
        let queued = agent_task_runs::Model::find(&ctx.db, 1).await.unwrap();
        assert_eq!(
            (
                queued.name.as_str(),
                queued.repo.as_str(),
                queued.status.as_str(),
                queued.prompt.as_str()
            ),
            ("investigate", src.as_str(), "queued", typed)
        );
        let page = request.get("/agent_task_runs/1").await.text();
        assert!(
            page.contains("m8r accepted this run. It starts within a minute"),
            "{page}"
        );
        assert!(
            page.contains("<h2>Prompt</h2>\n<pre>Find out why the &lt;login&gt; test is flaky."),
            "{page}"
        );
        // The form goes twice, as from a phone that lost its signal: that's the same run.
        let res = request.post("/agent_tasks/2/run").form(&run).await;
        assert_eq!(location(&res), "/agent_task_runs/1");
        // Other words are another run, behind it.
        let other = [("prompt", "Fix it now."), ("repos", src.as_str())];
        let res = request.post("/agent_tasks/2/run").form(&other).await;
        assert_eq!(location(&res), "/agent_task_runs/2");

        // A run in each of two repos: the browser goes to a list of those two, which says
        // the same of them. The two runs that waited before aren't theirs, and aren't there.
        let both = [
            ("prompt", "Only the entries since v2."),
            ("repos", src.as_str()),
            ("repos", tests.as_str()),
        ];
        let res = request.post("/agent_tasks/1/run").form(&both).await;
        assert_eq!(res.status_code(), 303);
        assert_eq!(location(&res), "/agent_task_runs?agent_task_id=1&id=3,4");
        let ours = "changelog</a><small>Only the entries since v2.</small></td>";
        let page = request.get("/agent_task_runs?agent_task_id=1&id=3,4").await.text();
        assert!(
            page.contains(
                "m8r accepted these runs. Each one that waits starts within a\n  minute, or \
                 after the runs that are ahead of it.\n  A run's page shows what it prints \
                 as it comes, and its report and artifacts when it's over.\n  You can leave, \
                 and come back to this address."
            ),
            "{page}"
        );
        assert_eq!(page.matches(ours).count(), 2, "{page}");
        assert_eq!(page.matches(r#"<td class="run-id">"#).count(), 2, "{page}");
        for id in [3, 4] {
            let link = format!(r#"<a href="/agent_task_runs/{id}">{id}</a>"#);
            assert!(page.contains(&link), "{page}");
        }
        assert!(
            page.contains(r#"<a href="/agent_task_runs?agent_task_id=1">All runs of this task</a>"#),
            "{page}"
        );
        // The form goes twice: the same two runs, and the same list.
        let res = request.post("/agent_tasks/1/run").form(&both).await;
        assert_eq!(location(&res), "/agent_task_runs?agent_task_id=1&id=3,4");
        // The list of all the task's runs has the two, and doesn't say who asked for them.
        // The other task's list has its own two.
        let page = request.get("/agent_task_runs?agent_task_id=1").await.text();
        assert_eq!(page.matches(r#"<td class="run-id">"#).count(), 2, "{page}");
        assert!(!page.contains("m8r accepted"), "{page}");
        assert!(!page.contains("All runs"), "{page}");
        let page = request.get("/agent_task_runs?agent_task_id=2").await.text();
        assert_eq!(page.matches(r#"<td class="run-id">"#).count(), 2, "{page}");
        assert!(page.contains("Fix it now."), "{page}");
        // A list that names runs has only the task's own of them.
        let page = request.get("/agent_task_runs?agent_task_id=2&id=3,4").await.text();
        assert!(page.contains("None of these runs is there any more."), "{page}");

        // A tick can start one of them before the browser gets there: the list still says
        // that m8r accepted them. Once each has started, it says that. When all are over,
        // the list has no more to say than their statuses.
        let db = &ctx.db;
        let started = |id| async move {
            let run = agent_task_runs::Model::find(db, id).await.unwrap();
            support::start(db, run, "p").await
        };
        let third = started(3).await;
        let page = request.get("/agent_task_runs?agent_task_id=1&id=3,4").await.text();
        assert!(
            page.contains("m8r accepted these runs. Each one that waits starts"),
            "{page}"
        );
        let fourth = started(4).await;
        let page = request.get("/agent_task_runs?agent_task_id=1&id=3,4").await.text();
        assert!(
            page.contains("m8r accepted these runs, and each has started.\n  A run's page"),
            "{page}"
        );
        for run in [third, fourth] {
            let run = run.into_active_model();
            let done = agent_task_runs::Status::Done;
            let over = run.finished(&ctx.db, done, "Done.".to_string(), String::new());
            over.await.unwrap();
        }
        let page = request.get("/agent_task_runs?agent_task_id=1&id=3,4").await.text();
        assert!(!page.contains("m8r accepted"), "{page}");
        assert_eq!(page.matches(ours).count(), 2, "{page}");
        // An id that's no run's, and one that's no number, name nothing.
        let page = request.get("/agent_task_runs?agent_task_id=1&id=4,99,x").await.text();
        assert_eq!(page.matches(r#"<td class="run-id">"#).count(), 1, "{page}");
        let page = request.get("/agent_task_runs?agent_task_id=1&id=99").await.text();
        assert!(page.contains("None of these runs is there any more."), "{page}");
        // One box of the two: one run, and its own page.
        let one = [("prompt", "Only the entries since v3."), ("repos", tests.as_str())];
        let res = request.post("/agent_tasks/1/run").form(&one).await;
        assert_eq!(location(&res), "/agent_task_runs/5");
        let queued = agent_task_runs::Model::find(&ctx.db, 5).await.unwrap();
        assert_eq!(queued.repo, tests);

        // No box: nothing is queued. The form says why, and what was typed is still there.
        let res = request
            .post("/agent_tasks/1/run")
            .form(&[("prompt", "Tag <v3>.")])
            .await;
        assert_eq!(res.status_code(), 200);
        let page = res.text();
        assert!(
            page.contains(r#"<div class="problem">Choose a repo to run in.</div>"#),
            "{page}"
        );
        assert!(
            page.contains(r#"name="prompt" rows="8" autofocus>Tag &lt;v3&gt;.</textarea>"#),
            "{page}"
        );
        assert_eq!(checked_in(&page, r#"<label for="run-prompt-1">"#), 0);
        // A repo that isn't the task's: the same, and the box that was checked still is.
        let elsewhere = [
            ("prompt", "Tag v3."),
            ("repos", tests.as_str()),
            ("repos", here.as_str()),
        ];
        let res = request.post("/agent_tasks/1/run").form(&elsewhere).await;
        assert_eq!(res.status_code(), 200);
        let page = res.text();
        assert!(
            page.contains("isn&#39;t one of the task&#39;s repos.</div>"),
            "{page}"
        );
        let checked = format!(r#"name="repos" value="{tests}" checked>"#);
        assert!(page.contains(&checked), "{page}");
        assert_eq!(checked_in(&page, r#"<label for="run-prompt-1">"#), 1);
        assert_eq!(agent_task_runs::Entity::find().count(&ctx.db).await.unwrap(), 5);

        // There's no run without a task.
        assert_eq!(request.get("/agent_tasks/9/run").await.status_code(), 404);
        let res = request.post("/agent_tasks/9/run").form(&run).await;
        assert_eq!(res.status_code(), 404);
        assert_eq!(agent_task_runs::Entity::find().count(&ctx.db).await.unwrap(), 5);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn run_takes_a_repo_by_its_path_from_the_repos_dir() {
    signed_in(|request, ctx| async move {
        // The clones are in a repos dir of their own, which the settings record names.
        let sandbox = Sandbox::new("run-repos-dir");
        let clones = sandbox.another_repo("clones");
        let clones = clones.to_string_lossy().into_owned();
        let moved = record::Model::keep_repos_in(&ctx.db, &clones).await;
        moved.unwrap().unwrap();
        // m8r has each repo as its form saves it: by its path from the repos dir.
        for path in ["o/r", "o/s"] {
            sandbox.another_repo(&format!("clones/{path}"));
            let params = repos::Params {
                path: path.to_string(),
                url: String::new(),
            };
            let made = repos::Model::create(&ctx.db, &sandbox.shell(), &params).await;
            assert_eq!(made.unwrap().unwrap().path, path);
        }
        let params = agent_tasks::Params {
            name: "ad hoc".to_string(),
            repos: "o/r\no/s".into(),
            schedule: "".into(),
            agent_id: support::agent(&ctx.db).await.id,
            ..agent_tasks::Params::default()
        };
        let (_, in_repos) = agent_tasks::Model::create(&ctx.db, &params)
            .await
            .unwrap()
            .unwrap();
        let paths: Vec<&str> = in_repos.iter().map(|repo| repo.path.as_str()).collect();
        assert_eq!(paths, ["o/r", "o/s"]);

        // What "Run" asks offers each repo by that path, checked.
        let page = request.get("/agent_tasks").await.text();
        for path in ["o/r", "o/s"] {
            let checked = format!(r#"<input type="checkbox" name="repos" value="{path}" checked>"#);
            assert!(run_dialog(&page, 1).contains(&checked), "{page}");
        }

        // The form sends the path as the page has it, and the run is in that repo.
        let run = [("prompt", "Say hello."), ("repos", "o/r")];
        let res = request.post("/agent_tasks/1/run").form(&run).await;
        assert_eq!(res.status_code(), 303, "{}", res.text());
        assert_eq!(location(&res), "/agent_task_runs/1");
        let queued = agent_task_runs::Model::find(&ctx.db, 1).await.unwrap();
        assert_eq!(
            (&*queued.repo, &*queued.prompt, &*queued.status),
            ("o/r", "Say hello.", "queued")
        );
        // The clone's whole place names the same repo: that's the same run, asked again.
        let whole = format!("{clones}/o/r");
        let run = [("prompt", "Say hello."), ("repos", whole.as_str())];
        let res = request.post("/agent_tasks/1/run").form(&run).await;
        assert_eq!(res.status_code(), 303, "{}", res.text());
        assert_eq!(location(&res), "/agent_task_runs/1");
        // Both boxes: a run in each repo, and the list of them.
        let run = [("prompt", "Both."), ("repos", "o/r"), ("repos", "o/s")];
        let res = request.post("/agent_tasks/1/run").form(&run).await;
        assert_eq!(res.status_code(), 303, "{}", res.text());
        assert_eq!(location(&res), "/agent_task_runs?agent_task_id=1&id=2,3");

        // The API takes the same paths.
        let token = token(&ctx, "phone", "agent_tasks").await;
        let run = |body: serde_json::Value| {
            let asked = request
                .post("/api/agent_tasks/1/run")
                .authorization_bearer(&token);
            async move {
                let res = asked.json(&body).await;
                (res.status_code().as_u16(), res.json::<serde_json::Value>())
            }
        };
        let (status, answer) =
            run(serde_json::json!({ "prompt": "Only s.", "repos": ["o/s"] })).await;
        assert_eq!(status, 200, "{answer}");
        assert_eq!(answer.as_array().unwrap().len(), 1, "{answer}");
        assert_eq!(
            (answer[0]["repo"].as_str(), answer[0]["prompt"].as_str()),
            (Some("o/s"), Some("Only s."))
        );
        // A path from another directory names none of the task's repos, so nothing is queued.
        let (status, answer) = run(serde_json::json!({ "repos": ["~/git/o/r"] })).await;
        assert_eq!(status, 400, "{answer}");
        assert_eq!(
            answer["description"].as_str(),
            Some("\"~/git/o/r\" isn't one of the task's repos.")
        );
        assert_eq!(
            agent_task_runs::Entity::find()
                .count(&ctx.db)
                .await
                .unwrap(),
            4
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn only_who_covers_the_tasks_gets_what_run_asks() {
    request::<App, _, _>(|request, ctx| async move {
        let task = support::unchecked(&ctx.db, "ad hoc", "/a", "cat").await;
        let waits = support::ask(&ctx.db, &task, "The first.").await;
        let run = [("prompt", "Fix the flaky test."), ("repos", "/a")];
        // The status of the form's page, and of what its Start sends.
        let statuses = |bearer: Option<String>| {
            let request = &request;
            async move {
                let (form, start) = (
                    request.get("/agent_tasks/1/run"),
                    request.post("/agent_tasks/1/run").form(&run),
                );
                let (form, start) = match bearer {
                    Some(bearer) => (
                        form.authorization_bearer(&bearer).await,
                        start.authorization_bearer(&bearer).await,
                    ),
                    None => (form.await, start.await),
                };
                (form.status_code().as_u16(), start.status_code().as_u16())
            }
        };

        // Not nobody, and not who reads the runs. A share link shows one run to a guest,
        // and asks for none.
        assert_eq!(statuses(None).await, (401, 401));
        let reader = token(&ctx, "reader", "agent_task_runs,repos").await;
        assert_eq!(statuses(Some(reader)).await, (403, 403));
        let link = share_path(&ctx, waits.id, 60);
        let query = link.split_once('?').unwrap().1;
        let res = request.get(&format!("/agent_tasks/1/run?{query}")).await;
        assert_eq!(res.status_code(), 401);
        let res = request
            .post(&format!("/agent_tasks/1/run?{query}"))
            .form(&run)
            .await;
        assert_eq!(res.status_code(), 401);
        assert_eq!(
            agent_task_runs::Entity::find()
                .count(&ctx.db)
                .await
                .unwrap(),
            1
        );

        // A token for the tasks gets the form, and its Start queues the run.
        let tasks = token(&ctx, "phone", "agent_tasks").await;
        assert_eq!(statuses(Some(tasks)).await, (200, 303));
        let queued = agent_task_runs::Model::find(&ctx.db, 2).await.unwrap();
        assert_eq!(
            (queued.prompt.as_str(), queued.status.as_str()),
            ("Fix the flaky test.", "queued")
        );
    })
    .await;
}
