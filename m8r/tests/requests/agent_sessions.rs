//! Sessions, as the pages and the API have them: a prompt starts one, its agent answers at
//! once, and someone replies.

use std::{fs, time::Duration};

use loco_rs::{app::AppContext, prelude::*, TestServer};
use m8r::models::{
    agent_session_turns as turns, agent_sessions as sessions, agents, artifacts, dashboards,
    settings as record,
};
use serde_json::{json, Value};
use serial_test::serial;

use crate::support::{self, location, sign_in, token, Sandbox};

/// Stands in for Claude Code in a session. It keeps what it was started with in files of
/// the sandbox, and prints a stream as the tool does: the name of the talk first. Files of
/// the sandbox say what else it does: `slow` makes it wait, `api` is a script that it runs,
/// and `fail` makes it end badly.
const CLAUDE: &str = r#"
dir=$(dirname "$0")/..
export dir
echo "$*" >>"$dir/args"
cat >"$dir/input"
pwd >"$dir/cwd"
say() {
  printf '%s\n' "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"$1\"}]},\"parent_tool_use_id\":null}"
}
echo '{"type":"system","subtype":"init","session_id":"s-9"}'
if [ -e "$dir/slow" ]; then
  say 'So far.'
  touch "$dir/started"
  sleep 30
fi
if [ -e "$dir/api" ]; then sh "$dir/api" >"$dir/api.out" 2>&1; fi
if [ -e "$dir/fail" ]; then
  echo 'claude: not signed in' >&2
  exit 3
fi
say 'Hello **there**.'
echo '{"type":"result","subtype":"success","is_error":false,"result":"Hello **there**."}'
"#;

/// How long a test waits for an agent: long, for a machine that's busy.
const PATIENCE: Duration = Duration::from_secs(30);

/// The app with a sandbox's shell, whose `claude` is `CLAUDE`, and a browser that's signed
/// in. The clones are in the sandbox.
async fn served(name: &str) -> (Sandbox, TestServer, AppContext) {
    let sandbox = Sandbox::new(name);
    let (mut request, ctx) = sandbox.served("cat").await;
    sandbox.tool("claude", CLAUDE);
    fs::create_dir_all(sandbox.path("git")).unwrap();
    let git = sandbox.path("git");
    let kept = record::Model::keep_repos_in(&ctx.db, &git.to_string_lossy()).await;
    kept.unwrap().unwrap();
    sign_in(&request, &ctx).await;
    request.add_header("sec-fetch-site", "same-origin");
    (sandbox, request, ctx)
}

/// An agent whose prompt is m8r's own part.
async fn agent(db: &DatabaseConnection, name: &str) -> agents::Model {
    let params = agents::Params {
        name: name.to_string(),
        tool: "claude".to_string(),
        model: "opus".to_string(),
        prompt: "{{ m8r_prompt }}".to_string(),
        ..agents::Params::default()
    };
    agents::Model::create(db, &params).await.unwrap().unwrap()
}

/// Wait until `there` says so.
async fn until(what: &str, there: impl Fn() -> bool) {
    let waited = tokio::time::timeout(PATIENCE, async {
        while !there() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    waited.await.unwrap_or_else(|_| panic!("{what} never came"));
}

/// Turn `id`, once it's over.
async fn over(db: &DatabaseConnection, id: i64) -> turns::Model {
    let waited = tokio::time::timeout(PATIENCE, async {
        loop {
            let turn = turns::Model::find(db, id).await.unwrap();
            if turn.is_over() {
                return turn;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    waited
        .await
        .unwrap_or_else(|_| panic!("turn {id} never ended"))
}

fn read(sandbox: &Sandbox, name: &str) -> String {
    fs::read_to_string(sandbox.path(name)).unwrap()
}

/// The names of the events in an answer from a turn's `/output`.
fn events(body: &str) -> Vec<String> {
    let name = |event: &str| {
        let line = event.lines().find_map(|line| line.strip_prefix("event:"));
        line.map(|name| name.trim().to_string())
    };
    body.split("\n\n").filter_map(name).collect()
}

/// The status and the body of an answer.
fn answer(res: &axum_test::TestResponse) -> (u16, Value) {
    (res.status_code().as_u16(), res.json())
}

fn bad_request(why: &str) -> (u16, Value) {
    (400, json!({ "error": "Bad Request", "description": why }))
}

#[tokio::test]
#[serial]
async fn a_prompt_on_the_home_page_starts_a_session_and_its_agent_answers() {
    let (sandbox, request, ctx) = served("sessions-home").await;
    let db = &ctx.db;

    // The home page is where m8r starts. With no agent, its box has nothing to start.
    let page = request.get("/").await.text();
    assert!(page.contains("<title>Home · m8r</title>"), "{page}");
    assert!(
        page.contains(r#"m8r has no agent yet. <a href="/agents/new">Add one</a>"#),
        "{page}"
    );
    assert!(!page.contains(r#"<form class="start""#), "{page}");
    let res = request
        .post("/agent_sessions")
        .form(&[("prompt", "Hello?")])
        .await;
    assert_eq!(res.status_code(), 200);
    let page = res.text();
    assert!(
        page.contains("m8r has no agent yet. Add one on the Agents page."),
        "{page}"
    );
    // What was typed is still there.
    assert!(page.contains(">Hello?</textarea>"), "{page}");

    // With one, the box is first on the page, and the dashboards are under it. It asks
    // for a prompt and nothing else: the default agent answers, in the home directory.
    agent(db, "opus").await;
    support::repo(db, "group/project", "").await;
    let page = request.get("/").await.text();
    let form = r#"<form class="start" method="post" action="/agent_sessions">"#;
    let (box_at, boards_at) = (page.find(form), page.find("<h2>Dashboards</h2>"));
    assert!(box_at.is_some() && box_at < boards_at, "{page}");
    assert!(
        page.contains("placeholder=\"Ask opus something. Enter starts a session"),
        "{page}"
    );
    assert!(!page.contains(r#"name="repo_id""#), "{page}");
    // The box has the switch for voice, and the page the script that works it.
    for part in [
        r#"<span class="voice" hidden>"#,
        r#"<input type="checkbox" data-voice="on"> Voice"#,
        r#"<button type="button" data-voice="talk" hidden>Talk</button>"#,
        r#"<script src="/static/voice.js?v="#,
    ] {
        assert!(page.contains(part), "{part}: {page}");
    }
    // The menu: the name goes home, and "AI" has the agents, the tasks, and what both did.
    assert!(page.contains(r#"<a href="/agents">Agents</a>"#), "{page}");
    assert!(
        page.contains(r#"<a href="/agent_tasks">Tasks</a>"#),
        "{page}"
    );
    assert!(
        page.contains(r#"<a href="/git_items">Git items</a>"#),
        "{page}"
    );
    for entry in [
        r#"<a href="/agent_sessions">Sessions</a>"#,
        r#"<a href="/agent_task_runs">Runs</a>"#,
    ] {
        assert!(page.contains(entry), "{entry}: {page}");
    }
    for gone in [
        r#"href="/dashboards""#,
        r#"href="/runs""#,
        r#"href="/watchlist""#,
    ] {
        assert!(!page.contains(gone), "{gone}: {page}");
    }

    // A prompt starts a session, and the browser goes to its page.
    let typed = "What changed in !12?\nSay it briefly.";
    let res = request
        .post("/agent_sessions")
        .form(&[("prompt", typed)])
        .await;
    assert_eq!(location(&res), "/agent_sessions/1");
    let first = over(db, 1).await;
    assert_eq!((first.status.as_str(), first.error.as_str()), ("done", ""));
    assert_eq!(first.output, "Hello **there**.");
    // The agent started with the line that m8r wrote, in the home directory, and got its
    // own prompt and then what was typed.
    assert_eq!(
        read(&sandbox, "args"),
        "-p --dangerously-skip-permissions --model opus --output-format stream-json --verbose \
         --include-partial-messages\n"
    );
    let input = read(&sandbox, "input");
    assert!(input.starts_with("You are running in m8r"), "{input}");
    assert!(input.ends_with(&format!("\n\n{typed}")), "{input}");
    assert_eq!(
        fs::canonicalize(read(&sandbox, "cwd").trim()).unwrap(),
        fs::canonicalize(std::env::home_dir().unwrap()).unwrap()
    );
    // The session has the tool's name for the talk. The file that the agent printed to is
    // gone: the turn's row has the answer.
    let session = sessions::Model::find(db, 1).await.unwrap();
    assert_eq!(
        (session.conversation.as_str(), session.repo_id),
        ("s-9", None)
    );
    assert!(!sandbox.path("data/turn-1.out").exists());

    // Its page has the prompt, the answer, and a box for a reply.
    let page = request.get("/agent_sessions/1").await.text();
    for part in [
        "<h1>Session 1: What changed in !12?</h1>",
        r#"with <a href="/agents/1">opus</a>"#,
        "the home directory",
        r#"<a href="/agent_sessions?agent_id=1">Sessions</a>"#,
        "<pre>What changed in !12?\nSay it briefly.</pre>",
        "<p>Hello <strong>there</strong>.</p>",
        r#"<span class="status done">done</span>"#,
        r#"<form class="reply" method="post" action="/agent_sessions/1/turns">"#,
        // The box for a reply has the switch for voice too.
        r#"<span class="voice" hidden>"#,
        r#"<script src="/static/voice.js?v="#,
    ] {
        assert!(page.contains(part), "{part}: {page}");
    }
    assert!(!page.contains("EventSource"), "{page}");

    // A reply takes the talk up: the tool gets the talk's name, and only what was typed.
    let res = request
        .post("/agent_sessions/1/turns")
        .form(&[("prompt", "And !13?")])
        .await;
    assert_eq!(location(&res), "/agent_sessions/1");
    assert_eq!(over(db, 2).await.status, "done");
    let args = read(&sandbox, "args");
    assert!(
        args.lines()
            .nth(1)
            .unwrap()
            .ends_with("--include-partial-messages --resume s-9"),
        "{args}"
    );
    assert_eq!(read(&sandbox, "input"), "And !13?");
    // A reply that says nothing starts nothing.
    let res = request
        .post("/agent_sessions/1/turns")
        .form(&[("prompt", "  ")])
        .await;
    assert_eq!(res.status_code(), 200);
    assert!(res.text().contains("Say what the agent is to do."));
    assert_eq!(turns::Entity::find().count(db).await.unwrap(), 2);

    // An agent's page starts a session too, in a repo's clone if one is chosen. The clone
    // isn't there, so the turn fails with why, and the session's page says it.
    let page = request.get("/agents/1").await.text();
    assert!(page.contains(form), "{page}");
    assert!(
        page.contains(r#"<input type="hidden" name="agent_id" value="1">"#),
        "{page}"
    );
    assert!(
        page.contains(r#"<option value="1">group/project</option>"#),
        "{page}"
    );
    let res = request
        .post("/agent_sessions")
        .form(&[("agent_id", "1"), ("repo_id", "1"), ("prompt", "Hello.")])
        .await;
    assert_eq!(location(&res), "/agent_sessions/2");
    let nowhere = over(db, 3).await;
    assert_eq!(nowhere.status, "failed");
    assert!(
        nowhere
            .error
            .ends_with("git/group/project isn't a directory."),
        "{}",
        nowhere.error
    );
    let page = request.get("/agent_sessions/2").await.text();
    assert!(
        page.contains("git/group/project isn&#x27;t a directory.</div>")
            || page.contains("git/group/project isn&#39;t a directory.</div>"),
        "{page}"
    );
    assert!(
        page.contains(r#"<span class="mono">group/project</span>"#),
        "{page}"
    );

    // What names an agent or a repo that m8r doesn't have starts nothing.
    for (sent, why) in [
        (
            [("agent_id", "9"), ("repo_id", ""), ("prompt", "Hello.")],
            "m8r has no such agent.",
        ),
        (
            [("agent_id", "1"), ("repo_id", "9"), ("prompt", "Hello.")],
            "m8r has no such repo.",
        ),
    ] {
        let res = request.post("/agent_sessions").form(&sent).await;
        assert_eq!(res.status_code(), 200);
        assert!(res.text().contains(why), "{why}");
    }
    assert_eq!(sessions::Entity::find().count(db).await.unwrap(), 2);

    // "Sessions" on an agent opens the list of the sessions with that agent chosen: its
    // sessions, newest first, and a box that starts one more with it.
    let page = request.get("/agent_sessions?agent_id=1").await.text();
    for part in [
        "<h1>Sessions</h1>",
        r#"<form class="row" method="get" action="/agent_sessions">"#,
        r#"<select name="agent_id" aria-label="Filter by agent">"#,
        r#"<option value="">All agents</option>"#,
        r#"<option value="1" selected>opus</option>"#,
        r#"<input type="hidden" name="agent_id" value="1">"#,
        r#"<th>ID</th><th class="rest">Name</th><th>Agent</th><th>Repo</th>"#,
    ] {
        assert!(page.contains(part), "{part}: {page}");
    }
    let (newer, older) = (
        page.find(r#"<a href="/agent_sessions/2">Hello.</a>"#),
        page.find(r#"<a href="/agent_sessions/1">What changed in !12?</a>"#),
    );
    assert!(newer.is_some() && newer < older, "{page}");
    assert!(
        page.contains(r#"<span class="status failed">failed</span>"#),
        "{page}"
    );
    assert_eq!(
        request
            .get("/agent_sessions?agent_id=9")
            .await
            .status_code(),
        404
    );
    assert!(
        page.contains(r#"<a href="/agent_sessions" aria-current="page">Sessions</a>"#),
        "{page}"
    );

    // "Sessions" in the menu lists the sessions of every agent, newest first, each with
    // its agent. The box there starts one with the default agent, in a repo to choose.
    agent(db, "sonnet").await;
    let sent = [("agent_id", "2"), ("prompt", "Good morning.")];
    let res = request.post("/agent_sessions").form(&sent).await;
    assert_eq!(location(&res), "/agent_sessions/3");
    over(db, 4).await;
    let page = request.get("/agent_sessions").await.text();
    for part in [
        "<title>Sessions · m8r</title>",
        "<h1>Sessions</h1>",
        r#"<summary aria-current="true">AI</summary>"#,
        r#"<a href="/agent_sessions" aria-current="page">Sessions</a>"#,
        r#"<th>ID</th><th class="rest">Name</th><th>Agent</th><th>Repo</th>"#,
        r#"<td class="nowrap" data-label="Agent"><a href="/agent_sessions?agent_id=2">sonnet</a></td>"#,
        r#"<td class="nowrap" data-label="Agent"><a href="/agent_sessions?agent_id=1">opus</a></td>"#,
        r#"<form class="start" method="post" action="/agent_sessions">"#,
        "placeholder=\"Ask opus something.",
        r#"<select name="repo_id" aria-label="Repo">"#,
    ] {
        assert!(page.contains(part), "{part}: {page}");
    }
    assert!(
        !page.contains(r#"<input type="hidden" name="agent_id""#),
        "{page}"
    );
    // Another agent's list has only its own.
    let other = request.get("/agent_sessions?agent_id=2").await.text();
    assert!(
        other.contains("placeholder=\"Ask sonnet something."),
        "{other}"
    );
    assert_eq!(
        other.matches(r#"<td class="run-id">"#).count(),
        1,
        "{other}"
    );
    let at = |id: i64| {
        page.find(&format!(
            r#"<td class="run-id"><a href="/agent_sessions/{id}">"#
        ))
    };
    assert!(at(3).is_some() && at(3) < at(2) && at(2) < at(1), "{page}");
    // A session's page is part of it.
    let page = request.get("/agent_sessions/1").await.text();
    assert!(
        page.contains(r#"<a href="/agent_sessions" aria-current="page">Sessions</a>"#),
        "{page}"
    );
    assert_eq!(request.get("/agent_sessions/9").await.status_code(), 404);
    let res = request
        .post("/agent_sessions/9/turns")
        .form(&[("prompt", "Hello.")])
        .await;
    assert_eq!(res.status_code(), 404);
}

#[tokio::test]
#[serial]
async fn an_answer_shows_as_it_comes_and_stop_ends_it() {
    let (sandbox, request, ctx) = served("sessions-stop").await;
    let db = &ctx.db;
    agent(db, "opus").await;
    fs::write(sandbox.path("slow"), "").unwrap();

    let res = request
        .post("/agent_sessions")
        .form(&[("prompt", "Take your time.")])
        .await;
    assert_eq!(location(&res), "/agent_sessions/1");
    until("the agent's start", || sandbox.path("started").exists()).await;

    // While the agent answers, the page listens for what it says, and has Stop in place
    // of the box for a reply.
    let page = request.get("/agent_sessions/1").await.text();
    for part in [
        "new EventSource('/api/agent_sessions/1/turns/1/output')",
        r#"<form class="row" method="post" action="/agent_sessions/1/stop">"#,
        r#"<span class="status running">running</span>"#,
        // With voice on, the page says what the agent says, and waits for the end of it.
        r#"<span class="voice" hidden>"#,
        r#"<script src="/static/voice.js?v="#,
        "if (!tool) window.m8rVoice?.tell(id, html, open);",
        "await window.m8rVoice?.over();",
    ] {
        assert!(page.contains(part), "{part}: {page}");
    }
    assert!(!page.contains(r#"<form class="reply""#), "{page}");
    // One prompt at a time, and the session stays while its agent answers.
    let res = request
        .post("/agent_sessions/1/turns")
        .form(&[("prompt", "Now?")])
        .await;
    assert_eq!(res.status_code(), 200);
    assert!(res.text().contains("The agent is still answering."));
    let res = request.post("/agent_sessions/1/remove").await;
    assert_eq!(res.status_code(), 200);
    assert!(res.text().contains("The agent is answering. Stop it first"));
    // And so does its agent.
    let res = request.post("/agents/1/remove").await;
    assert_eq!(res.status_code(), 200);
    assert!(res.text().contains("is answering in a session."));

    // What the agent says comes as events, until the turn is over. Stop ends the agent,
    // and the turn keeps what it said so far.
    let stop = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        request.post("/agent_sessions/1/stop").await
    };
    let (told, stopped) = tokio::join!(
        async { request.get("/api/agent_sessions/1/turns/1/output").await },
        stop
    );
    assert_eq!(location(&stopped), "/agent_sessions/1");
    let told = events(&told.text());
    assert_eq!(told.first().map(String::as_str), Some("start"), "{told:?}");
    assert!(told.iter().any(|name| name == "step"), "{told:?}");
    assert_eq!(told.last().map(String::as_str), Some("over"), "{told:?}");
    let turn = turns::Model::find(db, 1).await.unwrap();
    assert_eq!(
        (
            turn.status.as_str(),
            turn.output.as_str(),
            turn.error.as_str()
        ),
        ("stopped", "So far.", "")
    );
    let page = request.get("/agent_sessions/1").await.text();
    for part in [
        "<p>So far.</p>",
        "The agent was stopped here.",
        r#"<span class="status stopped">stopped</span>"#,
        r#"<form class="reply""#,
    ] {
        assert!(page.contains(part), "{part}: {page}");
    }
    // A turn that isn't the session's has no output there, and a stop with nothing to stop
    // changes nothing.
    let res = request.get("/api/agent_sessions/2/turns/1/output").await;
    assert_eq!(res.status_code(), 404);
    let res = request.post("/agent_sessions/1/stop").await;
    assert_eq!(location(&res), "/agent_sessions/1");
    assert_eq!(turns::Model::find(db, 1).await.unwrap().status, "stopped");

    // The session goes on: a reply takes the talk up, since the tool had said its name.
    fs::remove_file(sandbox.path("slow")).unwrap();
    fs::write(sandbox.path("fail"), "").unwrap();
    let res = request
        .post("/agent_sessions/1/turns")
        .form(&[("prompt", "Go on.")])
        .await;
    assert_eq!(location(&res), "/agent_sessions/1");
    // An agent that ends badly fails its turn, which says how it ended.
    let failed = over(db, 2).await;
    assert_eq!(failed.status, "failed");
    assert!(failed.error.contains('3'), "{}", failed.error);
    assert!(read(&sandbox, "args")
        .lines()
        .nth(1)
        .unwrap()
        .ends_with("--resume s-9"));

    // A session that's over goes, with its turns. The browser goes to its agent's sessions.
    let res = request.post("/agent_sessions/1/remove").await;
    assert_eq!(location(&res), "/agent_sessions?agent_id=1");
    assert_eq!(turns::Entity::find().count(db).await.unwrap(), 0);
    assert_eq!(request.get("/agent_sessions/1").await.status_code(), 404);
}

#[tokio::test]
#[serial]
async fn a_turns_agent_keeps_the_git_items_and_publishes_to_a_dashboard() {
    let (sandbox, request, ctx) = served("sessions-token").await;
    let db = &ctx.db;
    agent(db, "opus").await;
    // What the agent does with what m8r gave it: the API's address, its token, and the
    // command that publishes.
    fs::write(
        sandbox.path("api"),
        r#"
code() { curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Bearer $M8R_TOKEN" "$@"; }
echo "items $(code "$M8R_URL/api/git_items")"
echo "tasks $(code "$M8R_URL/api/agent_tasks")"
echo "sessions $(code "$M8R_URL/api/agent_sessions?agent_id=1")"
echo '<p>Hi</p>' >"$dir/page.html"
"$M8R_ARTIFACT" 'Report' "$dir/page.html" --dashboard 'Daily' >/dev/null && echo 'board ok'
"$M8R_ARTIFACT" 'Private' "$dir/page.html" >/dev/null 2>&1 || echo 'alone refused'
printf '%s' "$M8R_TOKEN" >"$dir/token"
"#,
    )
    .unwrap();

    let res = request
        .post("/agent_sessions")
        .form(&[("prompt", "Publish the report.")])
        .await;
    assert_eq!(location(&res), "/agent_sessions/1");
    let turn = over(db, 1).await;
    assert_eq!(turn.status, "done", "{}", turn.error);
    // It keeps the git items, as a run's agent does, and nothing else. A turn has no page
    // of its own for an artifact, so it publishes to a dashboard only.
    assert_eq!(
        read(&sandbox, "api.out"),
        "items 200\ntasks 403\nsessions 403\nboard ok\nalone refused\n"
    );
    let boards = dashboards::Model::list(db).await.unwrap();
    assert_eq!(boards.len(), 1);
    assert_eq!(boards[0].name, "Daily");
    let published = artifacts::Model::list(db, artifacts::Owner::Dashboard(boards[0].id));
    let published = published.await.unwrap();
    assert_eq!(published.len(), 1);
    assert_eq!(published[0].name, "Report");

    // The token ends with the turn.
    let kept = read(&sandbox, "token");
    let res = request
        .get("/api/git_items")
        .clear_cookies()
        .authorization_bearer(&kept)
        .await;
    assert_eq!(res.status_code(), 401);
    assert!(
        res.text()
            .contains("That turn is over, and so is its token."),
        "{}",
        res.text()
    );
}

#[tokio::test]
#[serial]
async fn the_api_starts_a_session_replies_stops_and_removes_it() {
    let (sandbox, request, ctx) = served("sessions-api").await;
    let db = &ctx.db;
    let all = token(&ctx, "test", "all").await;
    let own = token(&ctx, "sessions", "agent_sessions").await;
    let other = token(&ctx, "items", "git_items,agents").await;
    let api = "/api/agent_sessions";
    let post = |path: String, token: &str, body: Value| {
        let request = request.post(&path).clear_cookies();
        request.authorization_bearer(token).json(&body)
    };

    // A token covers the sessions by their own name.
    let res = post(api.into(), &other, json!({ "prompt": "Hello." })).await;
    assert_eq!(res.status_code(), 403);
    // With no agent, there's none to start.
    let res = post(api.into(), &own, json!({ "prompt": "Hello." })).await;
    assert_eq!(
        answer(&res),
        bad_request("m8r has no agent yet. Add one on the Agents page.")
    );
    agent(db, "opus").await;
    let second = agent(db, "second").await;
    for (body, why) in [
        (json!({ "prompt": " " }), "Say what the agent is to do."),
        (
            json!({ "prompt": "Hello.", "agent_id": 9 }),
            "m8r has no such agent.",
        ),
        (
            json!({ "prompt": "Hello.", "repo_id": 9 }),
            "m8r has no such repo.",
        ),
    ] {
        let res = post(api.into(), &own, body.clone()).await;
        assert_eq!(answer(&res), bad_request(why), "{body}");
    }
    // A session takes its agent's tool, model and effort: it has none of its own to send.
    let res = post(
        api.into(),
        &own,
        json!({ "prompt": "Hello.", "model": "opus" }),
    )
    .await;
    assert_eq!(res.status_code(), 422);
    assert_eq!(sessions::Entity::find().count(db).await.unwrap(), 0);

    // The default agent answers when the request names none. The answer is the session
    // with its first turn, which is in progress.
    let res = post(api.into(), &own, json!({ "prompt": "Hello.\nMore." })).await;
    let (status, started) = answer(&res);
    assert_eq!(status, 200, "{started}");
    assert_eq!(
        (
            &started["id"],
            &started["agent_id"],
            &started["repo_id"],
            &started["name"],
            &started["tool"],
            &started["status"],
        ),
        (
            &json!(1),
            &json!(1),
            &json!(null),
            &json!("Hello."),
            &json!("claude"),
            &json!("running"),
        )
    );
    let first = &started["turns"][0];
    assert_eq!(
        (&first["id"], &first["prompt"], &first["status"]),
        (&json!(1), &json!("Hello.\nMore."), &json!("running"))
    );
    assert!(first["finished_at"].is_null(), "{first}");
    over(db, 1).await;
    let get = |path: String, token: &str| {
        let request = request.get(&path).clear_cookies();
        request.authorization_bearer(token)
    };
    let (_, shown) = answer(&get(format!("{api}/1"), &own).await);
    let first = &shown["turns"][0];
    assert_eq!(
        (&shown["status"], &first["output"], &first["error"]),
        (&json!("done"), &json!("Hello **there**."), &json!(""))
    );
    assert!(first["finished_at"].is_string(), "{first}");
    assert!(
        first["command"]
            .as_str()
            .unwrap()
            .starts_with("claude -p --dangerously-skip-permissions --model opus"),
        "{first}"
    );
    assert!(first["input"]
        .as_str()
        .unwrap()
        .ends_with("\n\nHello.\nMore."));

    // A reply is the session's next turn.
    let res = post(format!("{api}/1/turns"), &own, json!({ "prompt": "And?" })).await;
    let (status, turn) = answer(&res);
    assert_eq!(status, 200, "{turn}");
    assert_eq!(
        (&turn["id"], &turn["agent_session_id"], &turn["input"]),
        (&json!(2), &json!(1), &json!("And?"))
    );
    over(db, 2).await;
    let res = post(format!("{api}/1/turns"), &own, json!({ "prompt": "" })).await;
    assert_eq!(answer(&res), bad_request("Say what the agent is to do."));
    let res = post(format!("{api}/9/turns"), &own, json!({ "prompt": "And?" })).await;
    assert_eq!(res.status_code(), 404);

    // Another agent's session, which is slow. Stop ends its agent, and the answer is the
    // session as it is then.
    fs::write(sandbox.path("slow"), "").unwrap();
    let body = json!({ "prompt": "Slowly.", "agent_id": second.id });
    let (status, slow) = answer(&post(api.into(), &all, body).await);
    assert_eq!((status, &slow["agent_id"]), (200, &json!(second.id)));
    until("the agent's start", || sandbox.path("started").exists()).await;
    let res = request
        .delete(&format!("{api}/2"))
        .clear_cookies()
        .authorization_bearer(&own)
        .await;
    assert_eq!(
        answer(&res),
        bad_request("The agent is answering. Stop it first, or remove the session when it's done.")
    );
    let (status, stopped) = answer(&post(format!("{api}/2/stop"), &own, json!({})).await);
    assert_eq!(
        (status, &stopped["status"], &stopped["turns"][0]["output"]),
        (200, &json!("stopped"), &json!("So far."))
    );

    // The sessions of an agent, newest first. The list names its agent.
    let (status, listed) = answer(&get(format!("{api}?agent_id=1"), &own).await);
    assert_eq!(status, 200);
    let listed = listed.as_array().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        (&listed[0]["id"], &listed[0]["status"]),
        (&json!(1), &json!("done"))
    );
    assert!(listed[0].get("turns").is_none());
    let (_, of_second) = answer(&get(format!("{api}?agent_id={}", second.id), &own).await);
    assert_eq!(of_second[0]["id"], json!(2));
    assert_eq!(get(api.into(), &own).await.status_code(), 400);

    // A turn that's over has its output still: the whole of it, and then that it's over.
    let res = get(format!("{api}/1/turns/1/output"), &own).await;
    assert_eq!(events(&res.text()).last().map(String::as_str), Some("over"));
    let res = get(format!("{api}/1/turns/1/output"), &other).await;
    assert_eq!(res.status_code(), 403);

    let res = request
        .delete(&format!("{api}/2"))
        .clear_cookies()
        .authorization_bearer(&own)
        .await;
    assert_eq!(answer(&res), (200, json!({})));
    assert_eq!(get(format!("{api}/2"), &own).await.status_code(), 404);
}
