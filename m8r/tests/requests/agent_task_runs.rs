use loco_rs::{
    prelude::*,
    testing::request::{request_with_config, RequestConfigBuilder},
};
use m8r::{
    app::App,
    models::{
        agent_task_runs::{self, Status},
        agent_tasks,
    },
    settings::Settings,
};
use serial_test::serial;

use crate::{
    stream::STREAM,
    support::{
        ask, line_of, location, queue, queue_one, share_from_page, share_path, shown, signed_in,
        start, token, unchecked,
    },
};

/// Where the review's comment is, which the run's report has a link to.
const COMMENT: &str = "https://git.example.com/g/p/-/merge_requests/1#note_5";

/// A run of the task `name` that's over. It printed markdown: a link to what it made, and
/// a script.
async fn reviewed(db: &DatabaseConnection, name: &str) -> agent_task_runs::Model {
    let run = queue(db, name, "/home/m8r/git/rxg", "claude -p").await;
    let run = start(db, run, "The <input>.").await;
    let printed = format!(
        "# Review\n\nLooks **good**. See [my comment]({COMMENT}).\n\n<script>alert(1)</script>\n"
    );
    run.into_active_model()
        .finished(db, Status::Done, printed, String::new())
        .await
        .unwrap()
}

#[tokio::test]
#[serial]
async fn a_new_install_says_how_to_set_it_up() {
    signed_in(|request, ctx| async move {
        // The Tasks page says it: a task is what m8r has to do.
        let res = request.get("/agent_tasks").await;
        assert_eq!(res.status_code(), 200);
        let page = res.text();
        assert!(page.contains("<h1>Tasks</h1>"), "{page}");
        assert!(page.contains("has nothing to do yet"), "{page}");
        // Here m8r manages no account, so its home is set up by hand.
        assert!(page.contains("It installs none of them."), "{page}");
        assert!(page.contains("<code>m8r shell</code>"), "{page}");
        for step in [
            r#"<a href="/repos">add the repos</a>"#,
            r#"<a href="/agents">add an agent</a>"#,
            r#"<a href="/agent_tasks/new">add a task</a>"#,
        ] {
            assert!(page.contains(step), "{step}: {page}");
        }
        assert!(!page.contains("Update now"), "{page}");
        // The list of every task's runs is there, and it's empty.
        let page = request.get("/agent_task_runs").await.text();
        assert!(page.contains("<h1>Runs</h1>"), "{page}");
        assert!(
            page.contains(
                r#"No runs yet. Queue one with a <a href="/agent_tasks">task</a>'s "Run"."#
            ),
            "{page}"
        );

        // With a task, m8r is set up, and its first run is yours to queue.
        unchecked(&ctx.db, "triage", "~/git/rxg", "claude -p").await;
        let page = request.get("/agent_tasks").await.text();
        assert!(!page.contains("has nothing to do yet"), "{page}");
        let page = request.get("/agent_task_runs?agent_task_id=1").await.text();
        assert!(page.contains("No runs yet."), "{page}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_tasks_runs_page_lists_the_queue_and_the_history() {
    signed_in(|request, ctx| async move {
        let db = &ctx.db;
        // The agent's command line is m8r's to write. What it holds shows as text.
        let command = "claude -p --model <opus>";
        let line = shown(&line_of(command));
        let task = unchecked(db, "triage", "/home/m8r/git/rxg", command).await;
        // "Runs" on a task opens the list of the runs, with that task chosen. A column goes
        // by its name, and one column has a run's three times.
        let tasks = request.get("/agent_tasks").await.text();
        assert!(
            tasks.contains(
                r#"<form method="get" action="/agent_task_runs"><input type="hidden" name="agent_task_id" value="1"><button>Runs</button></form>"#
            ),
            "{tasks}"
        );
        let runs = "/agent_task_runs?agent_task_id=1";
        let page = request.get(runs).await.text();
        for part in [
            "<h1>Runs</h1>",
            r#"<form class="row" method="get" action="/agent_task_runs">"#,
            r#"<select name="agent_task_id" aria-label="Filter by task">"#,
            r#"<option value="">All tasks</option>"#,
            r#"<option value="1" selected>triage</option>"#,
            "<th>ID</th><th>Name and prompt</th><th>Agent and repo</th><th>Status</th>\
             <th>Created, started and finished at</th></tr>",
            r#"No runs yet. Queue one with the task's "Run"."#,
        ] {
            assert!(page.contains(part), "{part}: {page}");
        }

        let run = queue_one(db, &task).await;
        let page = request.get(runs).await.text();
        assert!(
            page.contains(r#"<span class="status queued">queued</span>"#),
            "{page}"
        );
        // A time's run has no prompt of its own: its task's name is all.
        assert!(
            page.contains(
                r#"<td class="run-name"><a href="/agent_task_runs?agent_task_id=1">triage</a></td>"#
            ),
            "{page}"
        );
        // The list names the task's agent, and leaves the command to the run's page.
        let agent = shown(&format!("runs {command}"));
        assert!(
            page.contains(&format!(
                r#"<td class="run-repo"><a href="/agents/2">{agent}</a><br><span class="mono">/home/m8r/git/rxg</span></td>"#
            )),
            "{page}"
        );
        assert!(!page.contains(&line), "{page}");
        // It waits, so all that's known is when it was created.
        assert!(
            page.contains(r#"<td class="nowrap run-times">created at 20"#),
            "{page}"
        );

        // While a run is in progress, its page says how to read what it prints.
        let run = start(db, run, "The <input>.").await;
        let page = request.get(runs).await.text();
        assert!(
            page.contains(r#"<td class="nowrap run-times">started at 20"#),
            "{page}"
        );
        let page = request.get("/agent_task_runs/1").await.text();
        assert!(page.contains("<code>m8r task output id:1</code>"), "{page}");
        assert!(page.contains("Nothing yet."), "{page}");

        // It ends, and the list says how.
        run.into_active_model()
            .finished(
                db,
                Status::Failed,
                format!("# Done\n\nSee [my comment]({COMMENT}).\n\n<script>alert(1)</script>"),
                "the command exited with status 3".to_string(),
            )
            .await
            .unwrap();
        let page = request.get(runs).await.text();
        assert!(
            page.contains(r#"<span class="status failed">failed</span>"#),
            "{page}"
        );
        assert!(
            page.contains(r#"<a href="/agent_task_runs/1">1</a>"#),
            "{page}"
        );
        // And when it ran, and for how long. It started at once, so the list leaves out when
        // it was created.
        let times = page.split_once(r#"<td class="nowrap run-times">20"#);
        let times = times.unwrap().1;
        let times = times.split_once("</td>").unwrap().0;
        assert!(
            times.contains(" – ") && times.ends_with(" (0 s)"),
            "{times}"
        );

        // A run's page shows its command, what it printed and its input: what the command
        // got. It has no prompt of its own to show.
        let res = request.get("/agent_task_runs/1").await;
        assert_eq!(res.status_code(), 200);
        let page = res.text();
        assert!(page.contains(&format!("<pre>{line}</pre>")), "{page}");
        assert!(
            page.contains(
                "<h2>Input</h2>\n<div id=\"run-input\">\n<pre>The &lt;input&gt;.</pre>\n</div>"
            ),
            "{page}"
        );
        assert!(!page.contains("<h2>Prompt</h2>"), "{page}");
        assert!(page.contains("the command exited with status 3"), "{page}");
        assert!(!page.contains("m8r task output"), "{page}");
        assert!(page.contains(" · finished at 20"), "{page}");
        assert!(page.contains(" (0 s)</span></p>"), "{page}");

        // What it printed shows as markdown, and a tab away as it was printed. A link in it is
        // a link, and the HTML in it is text in both.
        assert!(page.contains("<h2>Output</h2>"), "{page}");
        for tab in [
            r#"<input type="radio" name="output" id="output-markdown" checked>"#,
            r#"<label for="output-markdown">Markdown</label>"#,
            r#"<label for="output-raw">Raw</label>"#,
        ] {
            assert!(page.contains(tab), "{tab}: {page}");
        }
        assert!(
            page.contains(&format!(
                "<div class=\"markdown\"><h1>Done</h1>\n\
                 <p>See <a href=\"{COMMENT}\" target=\"_blank\" rel=\"noopener noreferrer\">\
                 my comment</a>.</p>\n\
                 <pre><code>&lt;script&gt;alert(1)&lt;/script&gt;</code></pre>\n</div>"
            )),
            "{page}"
        );
        let raw = page.split_once("<div><pre># Done\n\n").unwrap().1;
        let raw = raw.split_once("</pre></div>").unwrap().0;
        assert!(raw.starts_with("See [my comment](https:"), "{raw}");
        assert!(raw.contains("\n\n&lt;script&gt;alert(1)&lt;"), "{raw}");
        assert!(!page.contains("<script>alert"), "{page}");

        assert_eq!(request.get("/agent_task_runs/99").await.status_code(), 404);
        // Another task's runs have none of this task's, and no task, no list. What names
        // no task at all is no filter.
        let review = unchecked(db, "review", "/home/m8r/git/rxg", "cat").await;
        let page = request.get("/agent_task_runs?agent_task_id=2").await.text();
        assert!(page.contains("No runs yet."), "{page}");
        assert!(
            page.contains(r#"<option value="2" selected>review</option>"#),
            "{page}"
        );
        let none = request.get("/agent_task_runs?agent_task_id=9").await;
        assert_eq!(none.status_code(), 404);
        let page = request.get("/agent_task_runs?agent_task_id=").await.text();
        assert!(page.contains(r#"<a href="/agent_task_runs/1">1</a>"#), "{page}");

        // "Runs" in the menu lists the runs of every task, newest first. Each has its
        // task's name, which goes to that task's runs, and the start of its own prompt's
        // first line under it. A long prompt is cut, so it takes no room from the rest.
        let long = format!("Look at <!12>, {}.\nBe brief.", "and then ".repeat(40));
        ask(db, &review, &long).await;
        let page = request.get("/agent_task_runs").await.text();
        for part in [
            "<title>Runs · m8r</title>",
            "<h1>Runs</h1>",
            r#"<summary aria-current="true">AI</summary>"#,
            r#"<a href="/agent_task_runs" aria-current="page">Runs</a>"#,
            r#"<option value="1">triage</option>"#,
            "<th>ID</th><th>Name and prompt</th><th>Agent and repo</th><th>Status</th>",
            r#"<td class="run-name"><a href="/agent_task_runs?agent_task_id=1">triage</a></td>"#,
            r#"<td class="run-name"><a href="/agent_task_runs?agent_task_id=2">review</a><small>Look at &lt;!12&gt;, and then "#,
            r#"<a href="/agents/3">runs cat</a><br>"#,
        ] {
            assert!(page.contains(part), "{part}: {page}");
        }
        let cut = page.split_once("<small>Look at ").unwrap().1;
        let cut = cut.split_once("</small>").unwrap().0;
        assert!(cut.len() < 180 && !cut.contains("Be brief."), "{cut}");
        // The stylesheet keeps it on one line.
        let styles = std::fs::read_to_string("assets/static/m8r.css").unwrap();
        assert!(
            styles.contains(".run-name small { display: block; max-width: min(24rem, 30vw); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }"),
            "{styles}"
        );
        let (newer, older) = (
            page.find(r#"<a href="/agent_task_runs/2">2</a>"#),
            page.find(r#"<a href="/agent_task_runs/1">1</a>"#),
        );
        assert!(newer.is_some() && newer < older, "{page}");
        // A task's runs and a run's page are part of it.
        for path in [runs, "/agent_task_runs/1"] {
            let page = request.get(path).await.text();
            assert!(
                page.contains(r#"<a href="/agent_task_runs" aria-current="page">Runs</a>"#),
                "{path}: {page}"
            );
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_runs_page_has_a_share_link_to_hand_on() {
    signed_in(|request, ctx| async move {
        reviewed(&ctx.db, "review").await;

        let page = request.get("/agent_task_runs/1").await.text();
        // "Share" opens the link, and a script copies it.
        assert!(page.contains("<summary>Share</summary>"), "{page}");
        assert!(page.contains("navigator.clipboard"), "{page}");
        let link = share_from_page(&ctx, &page);
        // The link is this run's page, with a token that's short enough to read: 27
        // characters that an address takes as they are.
        let token = link.strip_prefix("/agent_task_runs/1?token=").unwrap();
        assert_eq!(token.len(), 27, "{link}");
        assert!(
            token
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "{link}"
        );
        // It works for 72 hours, and the page says until when.
        assert!(page.contains("can read this page until 20"), "{page}");

        // What the link shows is the same for everyone: the run, and no way to the rest.
        let shared = request.get(link).await.text();
        assert!(shared.contains("<h1>Run 1: review in"), "{shared}");
        assert!(!shared.contains("<nav>"), "{shared}");
        assert!(!shared.contains("<summary>Share</summary>"), "{shared}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_share_link_opens_its_runs_page_and_nothing_else() {
    // The server keeps cookies, so a session would show if the link started one.
    let config = RequestConfigBuilder::new().save_cookies(true).build();
    request_with_config::<App, _, _>(config, |request, ctx| async move {
        let db = &ctx.db;
        let run = reviewed(db, "review").await;
        let other = reviewed(db, "triage").await;
        // m8r has an error, which is none of a guest's business.
        m8r::models::errors::Model::raise(db, "gh", "m8r finds no such command.", None)
            .await
            .unwrap();
        assert_eq!(request.get("/agent_task_runs/1").await.status_code(), 401);

        let link = share_path(&ctx, run.id, 60);
        let res = request.get(&link).await;
        assert_eq!(res.status_code(), 200);
        // The address holds the token: nothing keeps the page, and a link on it tells the
        // next site nothing. The browser keeps nothing either.
        assert_eq!(res.header("cache-control"), "no-store");
        assert_eq!(res.header("referrer-policy"), "no-referrer");
        assert!(res.maybe_header("set-cookie").is_none());
        let page = res.text();

        // The run, as its own page shows it. A link that it printed goes where it goes.
        assert!(page.contains("<h1>Run 1: review in"), "{page}");
        // Its command ended well, so it's done, and the page's styles have a color for that.
        assert!(
            page.contains(r#"<span class="status done">done</span>"#),
            "{page}"
        );
        assert!(page.contains(".status.done {"), "{page}");
        let line = shown(&line_of("claude -p"));
        assert!(page.contains(&format!("<pre>{line}</pre>")), "{page}");
        assert!(
            page.contains(&format!(
                "<h1>Review</h1>\n<p>Looks <strong>good</strong>. \
                 See <a href=\"{COMMENT}\" target=\"_blank\" rel=\"noopener noreferrer\">\
                 my comment</a>.</p>"
            )),
            "{page}"
        );
        assert!(page.contains("The &lt;input&gt;."), "{page}");
        assert!(!page.contains("<script"), "{page}");
        // And nothing of the rest of m8r: no way to another page, no stylesheet to ask for,
        // no errors, and no link to hand on.
        assert!(!page.contains("<nav>"), "{page}");
        assert!(!page.contains(r#"href="/"#), "{page}");
        assert!(
            page.contains("<style>") && !page.contains("m8r.css"),
            "{page}"
        );
        assert!(!page.contains("class=\"alert\""), "{page}");
        assert!(!page.contains("m8r finds no such command"), "{page}");
        assert!(!page.contains(r#"<details class="share""#), "{page}");

        // The token fits that run's page. It opens no other run, no other page and no
        // stylesheet.
        let held = link.split_once("?token=").unwrap().1.to_string();
        for path in [
            "/agent_task_runs/2",
            "/agent_task_runs?agent_task_id=1",
            "/",
            "/agent_tasks",
            "/static/m8r.css",
            "/agent_task_runs/1/",
        ] {
            let res = request.get(&format!("{path}?token={held}")).await;
            assert_eq!(res.status_code(), 401, "{path}");
        }
        // It reads the same run in the API, which a page's script asks: the run, and what it
        // prints. No other run there, and not the list.
        let res = request
            .get(&format!("/api/agent_task_runs/1?token={held}"))
            .await;
        assert_eq!(res.status_code(), 200);
        assert_eq!(res.header("cache-control"), "no-store");
        assert_eq!(res.json::<serde_json::Value>()["name"], "review");
        let res = request
            .get(&format!("/api/agent_task_runs/1/output?token={held}"))
            .await;
        assert_eq!(res.status_code(), 200);
        for path in [
            "/api/agent_task_runs/2",
            "/api/agent_task_runs",
            "/api/agent_task_runs/2/output",
            "/api",
        ] {
            let res = request.get(&format!("{path}?token={held}")).await;
            assert_eq!(res.status_code(), 401, "{path}");
        }
        // The token is for a link, and not for a header. And a guest changes nothing.
        let res = request
            .get("/api/agent_task_runs/1")
            .authorization_bearer(&held)
            .await;
        assert_eq!(res.status_code(), 401);
        assert_eq!(request.post(&link).await.status_code(), 401);
        // A token that was changed is none, and a token for the API is no share link.
        let mut changed = link.clone();
        let last = if changed.ends_with('A') { 'B' } else { 'A' };
        changed.pop();
        changed.push(last);
        assert_eq!(request.get(&changed).await.status_code(), 401);
        let api = token(&ctx, "reader", "agent_task_runs").await;
        let res = request
            .get(&format!("/agent_task_runs/1?token={api}"))
            .await;
        assert_eq!(res.status_code(), 401);
        // The link started no session: the same page without the token stays shut.
        assert_eq!(request.get("/agent_task_runs/1").await.status_code(), 401);

        // The other run has a link of its own.
        let res = request.get(&share_path(&ctx, other.id, 60)).await;
        assert_eq!(res.status_code(), 200);
        assert!(res.text().contains("<h1>Run 2: triage in"));
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_share_link_stops_working_when_its_time_is_up() {
    request::<App, _, _>(|request, ctx| async move {
        let run = reviewed(&ctx.db, "review").await;
        let link = share_path(&ctx, run.id, 1);
        assert_eq!(request.get(&link).await.status_code(), 200);

        // A link's time is in whole seconds, so wait it out.
        tokio::time::sleep(std::time::Duration::from_millis(2100)).await;

        // The link says that its time is up. Its holder can make no link on the server, so
        // the page doesn't say how.
        let res = request.get(&link).await;
        assert_eq!(res.status_code(), 401);
        let page = res.text();
        assert!(page.contains("That link to a run has expired."), "{page}");
        assert!(!page.contains("m8r code"), "{page}");
        assert!(!page.contains("Sign in with a code"), "{page}");
        assert!(!page.contains("Review"), "{page}");
        let query = link.split_once('?').unwrap().1;
        let artifact = format!("/agent_task_runs/{}/artifacts/1?{query}", run.id);
        let res = request.get(&artifact).await;
        assert_eq!(res.status_code(), 401);
        assert!(res.text().contains("That link to a run has expired."));

        // A new link for the same run works.
        let link = share_path(&ctx, run.id, 60);
        assert_eq!(request.get(&link).await.status_code(), 200);
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_guest_sees_a_run_that_is_not_over_as_far_as_it_is() {
    request::<App, _, _>(|request, ctx| async move {
        let run = queue(&ctx.db, "review", "/home/m8r/git/rxg", "claude -p").await;
        let run = start(&ctx.db, run, "p").await;

        let page = request.get(&share_path(&ctx, run.id, 60)).await.text();
        assert!(
            page.contains(r#"<span class="status running">running</span>"#),
            "{page}"
        );
        // A command on the server is no use to a guest.
        assert!(page.contains("Nothing yet."), "{page}");
        assert!(!page.contains("m8r task output"), "{page}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_runs_page_follows_the_run_while_it_is_in_progress() {
    signed_in(|request, ctx| async move {
        let db = &ctx.db;
        let run = queue(db, "review", "/home/m8r/git/rxg", "claude -p").await;

        // The page of a run that isn't over has a box for the text and one for the steps,
        // with nothing in them yet, and a script that asks the API for what the run prints.
        let page = request.get("/agent_task_runs/1").await.text();
        assert!(page.contains(r#"<div class="tabbed" hidden>"#), "{page}");
        assert!(
            page.contains(r#"<div class="markdown live steps"></div>"#),
            "{page}"
        );
        assert!(page.contains(r#"<pre class="live raw"></pre>"#), "{page}");
        assert!(
            page.contains("new EventSource(`/api/agent_task_runs/1/output${location.search}`)"),
            "{page}"
        );
        assert!(page.contains("Nothing yet."), "{page}");
        assert!(page.contains("--include-partial-messages"), "{page}");
        // The script takes these parts from the page when the run starts and when it ends.
        for part in [
            "run-heading",
            "run-status",
            "run-error",
            "run-command",
            "output",
            "run-input",
        ] {
            assert!(page.contains(&format!(r#" id="{part}""#)), "{part}: {page}");
        }

        // A guest, who holds the run's share link, watches the same way.
        let run = start(db, run, "The input.").await;
        let shared = request.get(&share_path(&ctx, run.id, 60)).await.text();
        assert!(shared.contains("new EventSource("), "{shared}");
        assert!(!shared.contains("m8r task output"), "{shared}");

        // The run ends. The page has the report, and no script for it.
        run.into_active_model()
            .finished(db, Status::Done, "# Review".to_string(), String::new())
            .await
            .unwrap();
        let page = request.get("/agent_task_runs/1").await.text();
        assert!(!page.contains("EventSource"), "{page}");
        assert!(
            page.contains(r#"<div class="markdown"><h1>Review</h1>"#),
            "{page}"
        );
    })
    .await;
}

/// The events of an answer from `/api/agent_task_runs/<id>/output`: each one's name and its data.
fn events(body: &str) -> Vec<(String, serde_json::Value)> {
    body.split("\n\n")
        .filter(|event| !event.trim().is_empty())
        .map(|event| {
            let field = |name: &str| {
                let line = event.lines().find_map(|line| line.strip_prefix(name));
                line.unwrap_or_else(|| panic!("no {name} in {event}"))
                    .trim()
            };
            let data = serde_json::from_str(field("data:")).unwrap();
            (field("event:").to_string(), data)
        })
        .collect()
}

#[tokio::test]
#[serial]
async fn the_api_sends_what_a_run_prints_as_it_comes() {
    use serde_json::json;
    signed_in(|request, ctx| async move {
        let db = &ctx.db;
        let run = queue(db, "review", "/home/m8r/git/rxg", "claude -p").await;
        let run = start(db, run, "The input.").await;
        // Where the run's command prints while the run is in progress.
        let printed = Settings::from_context(&ctx).unwrap().output_file(run.id);
        std::fs::create_dir_all(printed.parent().unwrap()).unwrap();
        let lines: Vec<&str> = STREAM.lines().collect();
        std::fs::write(&printed, format!("{}\n", lines[..5].join("\n"))).unwrap();

        // The answer lasts until the run is over. So the run ends while the request waits.
        let ends = async {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let answer = "## Review".to_string();
            run.into_active_model()
                .finished(db, Status::Done, answer, String::new())
                .await
                .unwrap();
        };
        let (res, ()) = tokio::join!(
            async { request.get("/api/agent_task_runs/1/output").await },
            ends
        );
        assert_eq!(res.status_code(), 200);
        assert_eq!(res.header("content-type"), "text/event-stream");
        // nginx would hold the events back.
        assert_eq!(res.header("x-accel-buffering"), "no");

        // First that all comes anew. Then the text, as it was written, and each step as
        // HTML: what the agent said, and the tools that it used. Then that the run is in
        // progress, for a page that shows it as waiting. Last, that the run is over.
        let bash = "command: glab mr view 12 --comments, description: Read MR 12";
        let agent = "description: Review MR 12, prompt: Review it.";
        let tool = |id: u64, name: &str, input: &str| {
            let html =
                format!("<ul>\n<li><strong>{name}</strong> <code>{input}</code></li>\n</ul>\n");
            json!({ "id": id, "html": html, "tool": true, "open": false })
        };
        assert_eq!(
            events(&res.text()),
            [
                ("start".to_string(), json!({})),
                (
                    "raw".to_string(),
                    json!({ "text": format!(
                        "I'll read the MR first.\n\n- **Bash** ` {bash} `\n- **Agent** ` {agent} `"
                    ) })
                ),
                (
                    "step".to_string(),
                    json!({ "id": 0, "html": "<p>I'll read the MR first.</p>\n", "tool": false,
                        "open": false })
                ),
                ("step".to_string(), tool(1, "Bash", bash)),
                ("step".to_string(), tool(2, "Agent", agent)),
                ("started".to_string(), json!({})),
                ("over".to_string(), json!({})),
            ]
        );

        // Of a run that's over, the answer says so at once.
        let names = |body: String| -> Vec<String> {
            events(&body).into_iter().map(|(name, _)| name).collect()
        };
        let res = request.get("/api/agent_task_runs/1/output").await;
        assert_eq!(names(res.text()), ["start", "over"]);

        // It's the runs' part of the API: a token for that reads it, and no other.
        let reader = token(&ctx, "reader", "agent_task_runs").await;
        let res = request
            .get("/api/agent_task_runs/1/output")
            .authorization_bearer(&reader)
            .await;
        assert_eq!(names(res.text()), ["start", "over"]);
        let duet = token(&ctx, "duet", "git_items").await;
        let res = request
            .get("/api/agent_task_runs/1/output")
            .authorization_bearer(&duet)
            .await;
        assert_eq!(res.status_code(), 403);
        assert_eq!(
            request
                .get("/api/agent_task_runs/9/output")
                .await
                .status_code(),
            404
        );
        // The tick removes the file when the run's report is saved.
        std::fs::remove_file(&printed).unwrap();
    })
    .await;
}

/// What a run printed, which goes when the test ends. It goes when the test fails too: the
/// next test's first run would have it as its own.
struct Printed(std::path::PathBuf);

impl Drop for Printed {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[tokio::test]
#[serial]
async fn the_stream_of_a_run_ends_when_what_let_its_caller_in_does() {
    use std::time::{Duration, Instant};

    use m8r::{controllers::api::agent_task_runs::RECHECK, models::tokens};
    signed_in(|request, ctx| async move {
        let db = &ctx.db;
        let run = queue(db, "review", "/home/m8r/git/rxg", "claude -p").await;
        let run = start(db, run, "The input.").await;
        let printed = Printed(Settings::from_context(&ctx).unwrap().output_file(run.id));
        std::fs::create_dir_all(printed.0.parent().unwrap()).unwrap();
        std::fs::write(&printed.0, "The agent writes.\n").unwrap();
        let reader = token(&ctx, "reader", "agent_task_runs").await;
        let link = share_path(&ctx, run.id, 60);
        let query = link.split_once('?').unwrap().1;
        let names = |body: String| -> Vec<String> {
            events(&body).into_iter().map(|(name, _)| name).collect()
        };
        let soon = Duration::from_millis(300);
        let patience = Duration::from_secs(30);

        // The run is in progress, and a page shows what it prints. The owner signs out. The
        // stream ends then, and waits for no check: it got what the run had printed, and
        // not that the run is over, which it isn't.
        let asked = Instant::now();
        let out = async {
            tokio::time::sleep(soon).await;
            let res = request.post("/passkeys/sign-out").await;
            assert_eq!(res.status_code(), 303);
        };
        let page = async { request.get("/api/agent_task_runs/1/output").await };
        let both = async { tokio::join!(page, out) };
        let (res, ()) = tokio::time::timeout(patience, both).await.unwrap();
        assert!(asked.elapsed() < RECHECK, "the stream waited for a check");
        assert_eq!(res.status_code(), 200);
        assert_eq!(names(res.text()), ["start", "raw", "step", "started"]);
        assert_eq!(
            request
                .get("/api/agent_task_runs/1/output")
                .await
                .status_code(),
            401
        );

        // A token's holder reads the stream, and the token is revoked. Nothing tells of
        // that, so the stream ends when m8r next asks the guard.
        let revoked = async {
            tokio::time::sleep(soon).await;
            assert!(tokens::Model::revoke(db, "reader").await.unwrap());
        };
        let script = async {
            let stream = request.get("/api/agent_task_runs/1/output");
            stream.authorization_bearer(&reader).await
        };
        let both = async { tokio::join!(script, revoked) };
        let (res, ()) = tokio::time::timeout(patience, both).await.unwrap();
        assert_eq!(names(res.text()), ["start", "raw", "step", "started"]);

        // A guest's stream is its run's: no session's end is its own. It lasts until the
        // run is over.
        crate::support::sign_in(&request, &ctx).await;
        let over = async {
            tokio::time::sleep(soon).await;
            let res = request.post("/sessions/end").await;
            assert_eq!(res.status_code(), 303);
            tokio::time::sleep(soon).await;
            let run = run.into_active_model();
            let report = "Done.".to_string();
            run.finished(db, Status::Done, report, String::new())
                .await
                .unwrap();
        };
        let guest = async {
            let stream = request.get(&format!("/api/agent_task_runs/1/output?{query}"));
            stream.clear_cookies().await
        };
        let both = async { tokio::join!(guest, over) };
        let (res, ()) = tokio::time::timeout(patience, both).await.unwrap();
        assert_eq!(names(res.text()).last().unwrap(), "over");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_page_that_is_open_on_a_run_that_is_dropped_can_say_that_it_is_gone() {
    signed_in(|request, ctx| async move {
        let db = &ctx.db;
        let run = queue(db, "review", "/home/m8r/git/rxg", "claude -p").await;
        // The page of a run that isn't over has a line for it, for a guest too. Nobody sees
        // the line until the script shows it.
        let gone = r#"<p class="muted gone" hidden>This run is gone."#;
        let link = share_path(&ctx, run.id, 60);
        let page = request.get("/agent_task_runs/1").await.text();
        assert!(page.contains(gone), "{page}");
        assert!(request.get(&link).await.text().contains(gone));

        // The task is removed while the page listens, and its run that waits goes with it.
        // The page is told that the run is over.
        let removed = async {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            agent_tasks::Model::remove(db, run.agent_task_id)
                .await
                .unwrap()
                .unwrap();
        };
        let (res, ()) = tokio::join!(
            async { request.get("/api/agent_task_runs/1/output").await },
            removed
        );
        let told: Vec<String> = events(&res.text())
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(told, ["start", "over"]);

        // The script then asks for the page again, and m8r has none. That answer has no part
        // for the page to take, so the script takes none. It puts the line where the page
        // said that the run waits, starts soon and can be removed, and takes the share link
        // away, which opens nothing now.
        assert_eq!(request.get("/agent_task_runs/1").await.status_code(), 404);
        assert_eq!(request.get(&link).await.status_code(), 404);
        // It does the same when m8r refuses the run's output for good: the run went while the
        // page had no connection, so nothing told the page that the run is over.
        assert_eq!(
            request
                .get("/api/agent_task_runs/1/output")
                .await
                .status_code(),
            404
        );
        for step in [
            "if (answer && !answer.ok) return answer.status;",
            "if (why === 404) gone();",
            "const line = output.querySelector('.gone');",
            "document.getElementById('run-status').replaceChildren(line);",
            "document.querySelector('details.share')?.remove();",
            "document.querySelector('#run-input p').textContent = 'Nothing.';",
            "if (events.readyState !== EventSource.CLOSED) return;",
            "if (answer?.status === 404) gone();",
        ] {
            assert!(page.contains(step), "{step}: {page}");
        }
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_run_that_m8r_accepted_says_so_and_shows_its_own_prompt() {
    signed_in(|request, ctx| async move {
        let db = &ctx.db;
        let task = unchecked(db, "ad hoc", "/home/m8r/git/rxg", "claude -p").await;
        let typed = "Fix the <flaky> test.\nThen say why it was flaky.";
        let run = ask(db, &task, typed).await;

        // The page of a run that waits says that m8r has it, and when it starts. The part
        // that says so is one that the page's script takes anew when the run starts.
        let page = request.get("/agent_task_runs/1").await.text();
        let status = page.split_once(r#"<div id="run-status">"#).unwrap().1;
        let status = status.split_once("<div id=\"run-error\">").unwrap().0;
        assert!(
            status.contains(r#"<span class="status queued">queued</span>"#),
            "{status}"
        );
        assert!(
            status.contains(
                "m8r accepted this run. It starts within a minute, or after the runs that are \
                 ahead of it."
            ),
            "{status}"
        );
        assert!(status.contains("come back to this address"), "{status}");
        // m8r says when the run is in progress. The page then takes that part anew, if it
        // still shows the run as waiting, and with it the heading, the command and the input:
        // the run gets its name and its command from its task when it starts.
        // The task's name goes to the list of its runs.
        let heading =
            "<div id=\"run-heading\">\n<h1>Run 1: <a href=\"/agent_task_runs?agent_task_id=1\">ad hoc</a> in ";
        assert!(page.contains(heading), "{page}");
        let command = format!(
            "<h2>Command</h2>\n<div id=\"run-command\">\n<pre>{}</pre>\n</div>",
            shown(&line_of("claude -p"))
        );
        assert!(page.contains(&command), "{page}");
        for step in [
            "const begun = ['run-heading', 'run-status', 'run-command', 'run-input'];",
            "on('started', async () => {\n      \
             if (document.querySelector('#run-status .status.queued')) failed(await refresh(begun));",
            "failed(await refresh([...begun, 'run-error', 'output', 'run-artifacts']));",
            // Without an answer the page says to load it again, and no error stops the script.
            "const turn = ++asked;\n      \
             const answer = await fetch(location.href, { cache: 'no-store' }).catch(() => null);",
            "if (text === null) return 'no answer';",
            "else if (why) output.querySelector('.lost').hidden = false;",
            // An answer that comes after the page asked again is behind, so it is dropped.
            "if (turn !== asked) return;",
        ] {
            assert!(page.contains(step), "{step}: {page}");
        }
        // Its own prompt is there, as it was typed. Its input isn't yet.
        assert!(
            page.contains(
                "<h2>Prompt</h2>\n<pre>Fix the &lt;flaky&gt; test.\nThen say why it was flaky.</pre>"
            ),
            "{page}"
        );
        assert!(
            page.contains("None yet: m8r compiles it when the run starts."),
            "{page}"
        );

        // The list of the task's runs has the first line of it.
        let page = request.get("/agent_task_runs?agent_task_id=1").await.text();
        assert!(
            page.contains("ad hoc</a><small>Fix the &lt;flaky&gt; test.</small></td>"),
            "{page}"
        );
        assert!(!page.contains("Then say why"), "{page}");
        // Each run of a task has its own, so the list tells them apart.
        ask(db, &task, "Update the changelog.").await;
        let page = request.get("/agent_task_runs?agent_task_id=1").await.text();
        assert!(
            page.contains("ad hoc</a><small>Update the changelog.</small></td>"),
            "{page}"
        );
        // The list of all the task's runs is the queue and the history: it says nothing of
        // who asked for which.
        assert!(!page.contains("m8r accepted"), "{page}");

        // The run starts: its page says that no more, and has what the command got. A guest
        // sees its prompt too.
        let run = start(db, run, "Review the open MRs.\n\nFix the <flaky> test.").await;
        let page = request.get("/agent_task_runs/1").await.text();
        assert!(!page.contains("m8r accepted"), "{page}");
        assert!(
            page.contains("<pre>Review the open MRs.\n\nFix the &lt;flaky&gt; test.</pre>"),
            "{page}"
        );
        let shared = request.get(&share_path(&ctx, run.id, 60)).await.text();
        assert!(
            shared.contains("<h2>Prompt</h2>\n<pre>Fix the &lt;flaky&gt; test."),
            "{shared}"
        );
        // And the link's words name what a guest reads.
        let page = request.get("/agent_task_runs/1").await.text();
        assert!(
            page.contains("including the prompt, input, output and all artifacts"),
            "{page}"
        );
    })
    .await;
}

#[tokio::test]
#[serial]
async fn a_run_that_waits_can_be_removed() {
    signed_in(|request, ctx| async move {
        let db = &ctx.db;
        let task = unchecked(db, "ad hoc", "/home/m8r/git/rxg", "claude -p").await;
        let mistake = ask(db, &task, "Delete the tests.").await;
        let kept = ask(db, &task, "Fix the tests.").await;

        // The page of a run that waits has the way to take it back.
        let page = request.get("/agent_task_runs/1").await.text();
        let remove = r#"<form method="post" action="/agent_task_runs/1/remove">"#;
        assert!(page.contains(remove), "{page}");
        assert!(
            page.contains(r#"<button class="danger">Remove</button>"#),
            "{page}"
        );
        // A guest reads the same page, and has no such way.
        let link = share_path(&ctx, mistake.id, 60);
        let shared = request.get(&link).await.text();
        assert!(shared.contains("m8r accepted this run."), "{shared}");
        assert!(!shared.contains("/remove"), "{shared}");
        assert!(!shared.contains("<form"), "{shared}");

        // It goes, and never starts. The other one waits on.
        let res = request.post("/agent_task_runs/1/remove").await;
        assert_eq!(res.status_code(), 303);
        // The browser goes to the list of the task's runs.
        assert_eq!(location(&res), "/agent_task_runs?agent_task_id=1");
        assert_eq!(request.get("/agent_task_runs/1").await.status_code(), 404);
        let next = agent_task_runs::Model::next_batch(db).await.unwrap();
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].id, kept.id);
        let page = request.get("/agent_task_runs?agent_task_id=1").await.text();
        assert!(!page.contains("Delete the tests."), "{page}");
        // There's nothing to remove twice.
        assert_eq!(
            request
                .post("/agent_task_runs/1/remove")
                .await
                .status_code(),
            404
        );
        assert_eq!(
            request
                .post("/agent_task_runs/9/remove")
                .await
                .status_code(),
            404
        );

        // While a run waits, its page says nothing of a removal that m8r refused, whatever
        // its address says.
        let refused = "This run has started, so m8r can't remove it.";
        let page = request
            .get("/agent_task_runs/2?remove=refused")
            .await
            .text();
        assert!(page.contains("m8r accepted this run."), "{page}");
        assert!(!page.contains(refused), "{page}");

        // A run that has started stays: its page has no such way. If someone asks all the
        // same, as a page that's still open can, the browser goes to the run's own address,
        // and the page there says why the run is still there. That address is one that the
        // page's script can take anew while the run goes on.
        let started = start(db, kept, "Fix the tests.").await;
        let page = request.get("/agent_task_runs/2").await.text();
        assert!(!page.contains("/remove"), "{page}");
        assert!(!page.contains(refused), "{page}");
        let res = request.post("/agent_task_runs/2/remove").await;
        assert_eq!(res.status_code(), 303);
        assert_eq!(location(&res), "/agent_task_runs/2?remove=refused");
        let res = request.get("/agent_task_runs/2?remove=refused").await;
        assert_eq!(res.status_code(), 200);
        let page = res.text();
        assert!(
            page.contains(&format!(r#"<div class="problem">{refused}</div>"#)),
            "{page}"
        );
        assert!(
            page.contains(r#"<span class="status running">running</span>"#),
            "{page}"
        );
        assert!(page.contains("fetch(location.href, "), "{page}");
        let run = agent_task_runs::Model::find(db, started.id).await.unwrap();
        assert_eq!(run.status, "running");
        // And so does one that's over.
        run.into_active_model()
            .finished(db, Status::Done, "Fixed.".to_string(), String::new())
            .await
            .unwrap();
        let res = request.post("/agent_task_runs/2/remove").await;
        assert_eq!(location(&res), "/agent_task_runs/2?remove=refused");
        assert!(agent_task_runs::Model::find(db, 2).await.is_ok());
        // The page says that the run has started only while it is in progress. The page's
        // script takes the status from this same address when the run ends.
        let page = request
            .get("/agent_task_runs/2?remove=refused")
            .await
            .text();
        assert!(
            page.contains(r#"<span class="status done">done</span>"#),
            "{page}"
        );
        assert!(!page.contains(refused), "{page}");
        // A run that failed before it started never did start.
        let missing = "The repo's directory is missing.".to_string();
        let never = ask(db, &task, "Run the tests.").await;
        let never = never.into_active_model();
        let never = never.finished(db, Status::Failed, String::new(), missing);
        let never = never.await.unwrap();
        let res = request
            .post(&format!("/agent_task_runs/{}/remove", never.id))
            .await;
        assert_eq!(location(&res), "/agent_task_runs/3?remove=refused");
        let page = request
            .get("/agent_task_runs/3?remove=refused")
            .await
            .text();
        assert!(
            page.contains(r#"<span class="status failed">failed</span>"#),
            "{page}"
        );
        assert!(!page.contains(refused), "{page}");
    })
    .await;
}

#[tokio::test]
#[serial]
async fn only_who_covers_the_tasks_removes_a_run_that_waits() {
    request::<App, _, _>(|request, ctx| async move {
        let db = &ctx.db;
        let task = unchecked(db, "ad hoc", "/home/m8r/git/rxg", "claude -p").await;
        let run = ask(db, &task, "Fix the tests.").await;
        let remove = |bearer: Option<String>| {
            let request = &request;
            async move {
                let asked = request.post("/agent_task_runs/1/remove");
                let res = match bearer {
                    Some(bearer) => asked.authorization_bearer(bearer).await,
                    None => asked.await,
                };
                res.status_code().as_u16()
            }
        };

        // Not nobody, and not a guest: a share link reads, and changes nothing.
        assert_eq!(remove(None).await, 401);
        let link = share_path(&ctx, run.id, 60);
        assert_eq!(request.post(&link).await.status_code(), 401);
        let query = link.split_once('?').unwrap().1;
        let res = request
            .post(&format!("/agent_task_runs/1/remove?{query}"))
            .await;
        assert_eq!(res.status_code(), 401);

        // A token for the runs reads them. Taking a run back undoes a task's "Run", so that
        // needs the tasks too: the page has no button for less, and m8r refuses the request.
        let reader = token(&ctx, "reader", "agent_task_runs,artifacts").await;
        let page = request
            .get("/agent_task_runs/1")
            .authorization_bearer(&reader)
            .await
            .text();
        assert!(page.contains("m8r accepted this run."), "{page}");
        assert!(!page.contains("/remove"), "{page}");
        let res = request
            .post("/agent_task_runs/1/remove")
            .authorization_bearer(&reader)
            .await;
        assert_eq!(res.status_code(), 403);
        assert_eq!(
            res.json::<serde_json::Value>(),
            serde_json::json!({
                "error": "forbidden",
                "description": "To remove a run that waits, a token must cover the tasks too.",
            })
        );
        // A token for the tasks alone doesn't cover a run's page.
        let tasks_only = token(&ctx, "agent_tasks", "agent_tasks").await;
        assert_eq!(remove(Some(tasks_only)).await, 403);
        assert!(agent_task_runs::Model::find(db, run.id).await.is_ok());

        // With both, the page has the button, and the run goes.
        let both = token(&ctx, "phone", "agent_task_runs,agent_tasks").await;
        let page = request
            .get("/agent_task_runs/1")
            .authorization_bearer(&both)
            .await
            .text();
        assert!(
            page.contains(r#"action="/agent_task_runs/1/remove""#),
            "{page}"
        );
        assert_eq!(remove(Some(both)).await, 303);
        assert!(agent_task_runs::Model::find(db, run.id).await.is_err());
    })
    .await;
}
