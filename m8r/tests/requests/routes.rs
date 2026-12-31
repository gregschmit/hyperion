//! Every route, for every kind of caller: who gets past the guard there, and who doesn't.
//!
//! `ROUTES` has a line for each route of the app, which says who gets in. A route with no
//! line fails the test. So whoever adds a route says who it's for, and the test asks as
//! each kind of caller to see that it's so.

use axum::{
    http::{header, HeaderMap, Method},
    response::IntoResponse,
};
use loco_rs::{app::Hooks, prelude::*, testing::request::request_with_config, TestServer};
use m8r::{
    app::App,
    initializers::access,
    models::{agent_task_runs::Status, sessions, tokens},
    terminals::{Terminals, MAX},
};
use serde_json::json;
use serial_test::serial;

use super::oauth::{connect, keeps_cookies, site};
use crate::{
    support::{code, queue, share_path, sign_in, start, token, with_passkey, Sandbox},
    terminals::shell,
};

/// Each route: its method, its path, and who gets past the guard there.
///
/// - `anyone`: every caller, a stranger too.
/// - `no token`: a stranger and a session, from one of m8r's own pages, and nothing that
///   sends a token.
/// - `session`: a session, and no token, whatever it covers.
/// - `token`: a token or a connection's token, and no session.
/// - The names of resources: a session, and a token whose scope covers each of them. Only
///   a token for everything covers one that no scope names, as `settings`. `+run` after
///   them: a run's own token too. `+share`: a share link of the run too.
///
/// A run's own token also gets in where a token for the git items does.
const ROUTES: &[(&str, &str, &str)] = &[
    ("POST", "/mcp", "token"),
    ("GET", "/", "dashboards"),
    ("GET", "/dashboards", "dashboards"),
    ("POST", "/dashboards", "dashboards"),
    ("GET", "/dashboards/{id}", "dashboards"),
    ("POST", "/dashboards/{id}/remove", "dashboards"),
    (
        "GET",
        "/dashboards/{dashboard_id}/artifacts/{id}",
        "dashboards",
    ),
    (
        "POST",
        "/dashboards/{dashboard_id}/artifacts/{id}/remove",
        "dashboards",
    ),
    ("GET", "/agents", "agents"),
    ("POST", "/agents", "agents"),
    ("GET", "/agents/new", "agents"),
    ("GET", "/agents/{id}", "agents"),
    ("POST", "/agents/{id}", "agents"),
    ("POST", "/agents/{id}/remove", "agents"),
    // The list of an agent's sessions is a page of the agent.
    ("GET", "/agents/{id}/sessions", "agents"),
    // The walk sends no prompt, so a caller who gets in starts no agent.
    ("POST", "/agent_sessions", "agent_sessions"),
    ("GET", "/agent_sessions/{id}", "agent_sessions"),
    ("POST", "/agent_sessions/{id}/turns", "agent_sessions"),
    ("POST", "/agent_sessions/{id}/stop", "agent_sessions"),
    ("POST", "/agent_sessions/{id}/remove", "agent_sessions"),
    ("GET", "/agent_task_runs/{id}", "agent_task_runs +share"),
    // What takes a run back undoes a task's "Run".
    (
        "POST",
        "/agent_task_runs/{id}/remove",
        "agent_task_runs agent_tasks",
    ),
    (
        "GET",
        "/agent_task_runs/{run_id}/artifacts/{id}",
        "agent_task_runs +share",
    ),
    (
        "POST",
        "/agent_task_runs/{run_id}/artifacts/{id}/remove",
        "agent_task_runs",
    ),
    ("GET", "/git_items", "git_items"),
    ("POST", "/git_items", "git_items"),
    ("POST", "/git_items/{id}", "git_items"),
    ("POST", "/git_items/{id}/remove", "git_items"),
    ("GET", "/agent_tasks", "agent_tasks"),
    ("POST", "/agent_tasks", "agent_tasks"),
    ("GET", "/agent_tasks/new", "agent_tasks"),
    ("GET", "/agent_tasks/{id}", "agent_tasks"),
    ("POST", "/agent_tasks/{id}", "agent_tasks"),
    ("POST", "/agent_tasks/{id}/enable", "agent_tasks"),
    ("POST", "/agent_tasks/{id}/disable", "agent_tasks"),
    ("POST", "/agent_tasks/{id}/remove", "agent_tasks"),
    ("GET", "/agent_tasks/{id}/run", "agent_tasks"),
    ("POST", "/agent_tasks/{id}/run", "agent_tasks"),
    // The list of a task's runs is a page of the task.
    ("GET", "/agent_tasks/{id}/runs", "agent_tasks"),
    ("GET", "/repos", "repos"),
    ("POST", "/repos", "repos"),
    ("POST", "/repos/{id}", "repos"),
    ("POST", "/repos/{id}/remove", "repos"),
    ("GET", "/terminals", "terminals"),
    ("POST", "/terminals", "terminals"),
    // The Repos page's "Clone": it opens a terminal, so `repos` doesn't cover it.
    ("POST", "/terminals/clone", "terminals"),
    ("GET", "/terminals/{id}", "terminals"),
    ("POST", "/terminals/{id}/close", "terminals"),
    ("GET", "/settings", "settings"),
    ("POST", "/settings", "settings"),
    ("POST", "/settings/restart", "settings"),
    // The commands of the dotfiles repo run as the account, and no scope names them.
    ("GET", "/tools", "tools"),
    ("POST", "/tools/check", "tools"),
    ("POST", "/tools/{command}", "tools"),
    ("GET", "/errors", "errors"),
    ("GET", "/connections", "connections"),
    ("POST", "/connections/{id}/revoke", "connections"),
    // Who gets in: a session's alone to see and to change.
    ("GET", "/passkeys", "session"),
    ("POST", "/passkeys/register/start", "session"),
    ("POST", "/passkeys/register/finish", "session"),
    ("POST", "/passkeys/{id}/remove", "session"),
    ("POST", "/passkeys/sign-out", "session"),
    ("POST", "/sessions/end", "session"),
    ("POST", "/sessions/{id}/end", "session"),
    ("POST", "/sign_in_codes", "session"),
    ("GET", "/oauth/authorize", "session"),
    ("POST", "/oauth/authorize", "session"),
    // The ways in.
    ("POST", "/passkeys/login/start", "no token"),
    ("POST", "/passkeys/login/finish", "no token"),
    ("POST", "/sign_in_codes/use", "no token"),
    ("POST", "/oauth/token", "no token"),
    ("GET", "/.well-known/oauth-protected-resource", "anyone"),
    ("GET", "/.well-known/oauth-protected-resource/mcp", "anyone"),
    ("GET", "/.well-known/oauth-authorization-server", "anyone"),
    ("GET", "/api/git_items", "git_items"),
    ("POST", "/api/git_items", "git_items"),
    ("GET", "/api/git_items/{id}", "git_items"),
    ("PATCH", "/api/git_items/{id}", "git_items"),
    ("DELETE", "/api/git_items/{id}", "git_items"),
    ("GET", "/api/repos", "repos"),
    ("POST", "/api/repos", "repos"),
    ("GET", "/api/repos/{id}", "repos"),
    ("PATCH", "/api/repos/{id}", "repos"),
    ("DELETE", "/api/repos/{id}", "repos"),
    ("GET", "/api/agents", "agents"),
    ("POST", "/api/agents", "agents"),
    ("GET", "/api/agents/{id}", "agents"),
    ("PATCH", "/api/agents/{id}", "agents"),
    ("DELETE", "/api/agents/{id}", "agents"),
    ("GET", "/api/agent_sessions", "agent_sessions"),
    ("POST", "/api/agent_sessions", "agent_sessions"),
    ("GET", "/api/agent_sessions/{id}", "agent_sessions"),
    ("DELETE", "/api/agent_sessions/{id}", "agent_sessions"),
    ("POST", "/api/agent_sessions/{id}/turns", "agent_sessions"),
    ("POST", "/api/agent_sessions/{id}/stop", "agent_sessions"),
    (
        "GET",
        "/api/agent_sessions/{id}/turns/{turn_id}/output",
        "agent_sessions",
    ),
    ("GET", "/api/agent_tasks", "agent_tasks"),
    ("POST", "/api/agent_tasks", "agent_tasks"),
    ("GET", "/api/agent_tasks/{id}", "agent_tasks"),
    ("PATCH", "/api/agent_tasks/{id}", "agent_tasks"),
    ("DELETE", "/api/agent_tasks/{id}", "agent_tasks"),
    ("POST", "/api/agent_tasks/{id}/run", "agent_tasks"),
    ("GET", "/api/agent_task_runs", "agent_task_runs"),
    ("GET", "/api/agent_task_runs/{id}", "agent_task_runs +share"),
    (
        "GET",
        "/api/agent_task_runs/{id}/output",
        "agent_task_runs +share",
    ),
    // A run attaches what it made.
    ("POST", "/api/artifacts", "artifacts +run"),
    ("GET", "/api/settings", "settings"),
    ("PATCH", "/api/settings", "settings"),
    ("GET", "/api/terminals/{id}/socket", "terminals"),
];

/// Who asks.
enum Caller {
    Stranger,
    /// A new session that a sign-in code started.
    CodeSession,
    /// A new session that a passkey started.
    PasskeySession,
    /// A token of `task token`, with its scope.
    Token(&'static str, String),
    /// The own token of a run that's in progress.
    RunToken(String),
    /// A connection's access token.
    Connection(String),
    /// The query of a share link, for the run that the walk asks for.
    Share(String),
}

impl Caller {
    /// Whether the line of a route says that this caller gets past the guard.
    fn gets_in(&self, who: &str) -> bool {
        let (resources, also) = who.split_once(" +").unwrap_or((who, ""));
        let covered = |scope: &str| match resources {
            "anyone" | "token" => true,
            "no token" | "session" => false,
            resources => resources
                .split(' ')
                .all(|resource| tokens::covers(scope, resource)),
        };
        match self {
            Self::Stranger => matches!(resources, "anyone" | "no token"),
            Self::CodeSession | Self::PasskeySession => resources != "token",
            Self::Token(scope, _) => covered(scope),
            Self::RunToken(_) => covered("git_items") || also == "run",
            Self::Connection(_) => matches!(resources, "anyone" | "token"),
            Self::Share(_) => matches!(resources, "anyone" | "no token") || also == "share",
        }
    }

    fn name(&self) -> String {
        match self {
            Self::Stranger => "a stranger".into(),
            Self::CodeSession => "a sign-in code's session".into(),
            Self::PasskeySession => "a passkey's session".into(),
            Self::Token(scope, _) => format!("a token for {scope}"),
            Self::RunToken(_) => "a run's own token".into(),
            Self::Connection(_) => "a connection's token".into(),
            Self::Share(_) => "a share link".into(),
        }
    }
}

/// The cookie that an answer sets, as a browser sends it back.
fn cookie_of(headers: &HeaderMap) -> String {
    let cookie = headers[header::SET_COOKIE].to_str().unwrap();
    cookie.split(';').next().unwrap().to_string()
}

/// The cookie of a new session that a sign-in code started.
async fn code_session(request: &TestServer, ctx: &AppContext) -> String {
    let res = request
        .post("/sign_in_codes/use")
        .clear_cookies()
        .do_not_save_cookies()
        .add_header("sec-fetch-site", "same-origin")
        .form(&[("code", code(ctx).await)])
        .await;
    assert_eq!(res.status_code(), 303, "{}", res.text());
    cookie_of(res.headers())
}

/// The cookie of a new session that the passkey started.
async fn passkey_session(ctx: &AppContext, passkey_id: i64) -> String {
    let started = sessions::Model::start(&ctx.db, Some(passkey_id)).await;
    let session = access::session_started(ctx, &HeaderMap::new(), started.unwrap()).await;
    cookie_of((session.unwrap(), ()).into_response().headers())
}

#[tokio::test]
#[serial]
async fn every_route_lets_in_the_callers_that_its_line_names_and_no_other() {
    request_with_config::<App, _, _>(keeps_cookies(), |mut request, ctx| async move {
        // Every place for a terminal is taken, so a request that gets in opens no shell.
        let sandbox = Sandbox::new("routes");
        let terminals = Terminals::of(&ctx).unwrap();
        for _ in 0..MAX {
            terminals.open(&shell(&sandbox), "kept", "cat").unwrap();
        }

        // A connection, which a signed-in owner approves.
        sign_in(&request, &ctx).await;
        request.add_header("sec-fetch-site", "same-origin");
        let site = site(&ctx).await;
        let connected = connect(&request, &site, "/client.json", &["agent_task_runs"]).await;
        request.clear_cookies();
        request.clear_headers();

        // The run that the walk asks for is over, so its output is a stream that ends.
        // Another one is in progress, which is as long as its own token works.
        let run = queue(&ctx.db, "review", "/a", "cat").await;
        let run = start(&ctx.db, run, "p").await.into_active_model();
        let run = run.finished(&ctx.db, Status::Done, String::new(), String::new());
        let run = run.await.unwrap();
        let working = queue(&ctx.db, "triage", "/b", "cat").await;
        let working = start(&ctx.db, working, "p").await;
        let passkey = with_passkey(&ctx).await;
        let share = share_path(&ctx, run.id, 600);
        let share = share.split_once('?').unwrap().1.to_string();

        let mut callers = vec![
            Caller::Stranger,
            Caller::CodeSession,
            Caller::PasskeySession,
            Caller::RunToken(access::run_token(&ctx, working.id, 600).unwrap()),
            Caller::Connection(connected.access_token),
            Caller::Share(share),
        ];
        for scope in tokens::RESOURCES.into_iter().chain(["all"]) {
            let made = token(&ctx, &format!("for {scope}"), scope).await;
            callers.push(Caller::Token(scope, made));
        }

        // Each route of the app, with each method that it takes, has its line. The MCP
        // endpoint takes every method, and the app names none for it.
        let mcp = ROUTES.iter().filter(|(_, uri, _)| *uri == "/mcp");
        let mut asked: Vec<(Method, String, &str)> = mcp
            .map(|(_, uri, who)| (Method::POST, (*uri).to_string(), *who))
            .collect();
        let mut no_line = Vec::new();
        for route in App::routes(&ctx).collect() {
            for method in &route.actions {
                let line = ROUTES
                    .iter()
                    .find(|(of, uri, _)| of == &method.as_str() && *uri == route.uri);
                match line {
                    Some((_, _, who)) => asked.push((method.clone(), route.uri.clone(), who)),
                    None => no_line.push(format!("{method} {}", route.uri)),
                }
            }
        }
        assert!(
            no_line.is_empty(),
            "`ROUTES` has no line for these routes, which says who gets in: {no_line:#?}"
        );
        assert_eq!(
            asked.len(),
            ROUTES.len(),
            "`ROUTES` has a line for no route"
        );

        let mut wrong = Vec::new();
        for (method, uri, who) in &asked {
            // A part of a path that names a row gets the run, or a row that isn't there.
            let parts = uri.split('/').map(|part| match part {
                "{id}" | "{run_id}" if uri.contains("/agent_task_runs/") => run.id.to_string(),
                part if part.starts_with('{') => "999".to_string(),
                part => part.to_string(),
            });
            let path = parts.collect::<Vec<_>>().join("/");
            for caller in &callers {
                let address = match caller {
                    Caller::Share(query) => format!("{path}?{query}"),
                    _ => path.clone(),
                };
                // As a browser says of one of m8r's own pages: the ways in need that much,
                // and so does a change on a session. Nothing else gets more by it.
                let mut ask = request
                    .method(method.clone(), &address)
                    .clear_cookies()
                    .do_not_save_cookies()
                    .add_header("sec-fetch-site", "same-origin");
                match caller {
                    Caller::Stranger | Caller::Share(_) => {}
                    Caller::CodeSession => {
                        ask = ask.add_header("cookie", code_session(&request, &ctx).await);
                    }
                    Caller::PasskeySession => {
                        ask = ask.add_header("cookie", passkey_session(&ctx, passkey.id).await);
                    }
                    Caller::Token(_, token)
                    | Caller::RunToken(token)
                    | Caller::Connection(token) => {
                        ask = ask.authorization_bearer(token);
                    }
                }
                if path == "/mcp" {
                    let message = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });
                    ask = ask
                        .add_header("accept", "application/json, text/event-stream")
                        .json(&message);
                }
                // The guard's answer to whom it keeps out is 401 or 403, and nothing that
                // answers a caller who got in says either here.
                let status = ask.await.status_code().as_u16();
                let got_in = !matches!(status, 401 | 403);
                if got_in != caller.gets_in(who) {
                    let name = caller.name();
                    wrong.push(format!("{method} {path} as {name}: {status}, for `{who}`"));
                }
            }
        }
        terminals.close_all().await;
        assert!(wrong.is_empty(), "{wrong:#?}");
    })
    .await;
}
