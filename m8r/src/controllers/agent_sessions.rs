#![allow(clippy::missing_errors_doc)]
use axum::Extension;
use loco_rs::prelude::*;
use serde::Deserialize;
use serde_json::{json, Value};

use super::agents::repo_choices;
use crate::{
    initializers::access::Caller,
    models::{
        agent_session_turns as turns,
        agent_sessions::{self, Params},
        agents, repos,
    },
    turns::Turns,
    views,
};

/// How many sessions the list shows: the latest.
const SESSIONS: u64 = 200;

/// What a form sends to start a session. A select sends its number as text, and blank for
/// none.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Sent {
    agent_id: String,
    repo_id: String,
    prompt: String,
}

impl From<Sent> for Params {
    fn from(sent: Sent) -> Self {
        Self {
            agent_id: sent.agent_id.trim().parse().ok(),
            repo_id: sent.repo_id.trim().parse().ok(),
            prompt: sent.prompt,
        }
    }
}

/// What a reply's form sends.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Replied {
    prompt: String,
}

/// Start a session as `params` say, and its agent with it: the session, or why there's
/// none. The pages and the API start one so.
pub(super) async fn begin(
    ctx: &AppContext,
    params: &Params,
) -> Result<std::result::Result<agent_sessions::Model, String>> {
    let agent = match params.agent_id {
        Some(id) => agents::Entity::find_by_id(id).one(&ctx.db).await?,
        None => agents::Model::default(&ctx.db).await?,
    };
    let Some(agent) = agent else {
        return Ok(Err(match params.agent_id {
            Some(_) => "m8r has no such agent.".to_string(),
            None => "m8r has no agent yet. Add one on the Agents page.".to_string(),
        }));
    };
    let repo = match params.repo_id {
        Some(id) => match repos::Entity::find_by_id(id).one(&ctx.db).await? {
            Some(repo) => Some(repo),
            None => return Ok(Err("m8r has no such repo.".to_string())),
        },
        None => None,
    };
    let turns = Turns::of(ctx)?;
    let started = agent_sessions::Model::start(&ctx.db, &agent, repo.as_ref(), &params.prompt);
    let (session, turn) = match started.await? {
        Ok(started) => started,
        Err(problem) => return Ok(Err(problem)),
    };
    // A turn that can't start is over, and its session's page says why.
    let _ = turns.start(ctx, &session, turn).await?;
    Ok(Ok(session))
}

/// Reply in session `id`, and start its agent: the turn, or why there's none.
pub(super) async fn answer(
    ctx: &AppContext,
    id: i64,
    prompt: &str,
) -> Result<std::result::Result<turns::Model, String>> {
    let session = agent_sessions::Model::find(&ctx.db, id).await?;
    let turns = Turns::of(ctx)?;
    let turn = match session.reply(&ctx.db, prompt).await? {
        Ok(turn) => turn,
        Err(problem) => return Ok(Err(problem)),
    };
    // The session's next turn takes the talk up by the name that the tool gave it.
    let _ = turns.start(ctx, &session, turn.clone()).await?;
    Ok(Ok(turn))
}

/// Stop the agent of session `id`, if it's answering. A turn that this process doesn't
/// have is one that nothing answers: it fails, so that the session can go on.
pub(super) async fn halt(ctx: &AppContext, id: i64) -> Result<()> {
    let turns = Turns::of(ctx)?;
    for turn in turns::Model::of_session(&ctx.db, id).await? {
        if turn.is_over() || turns.stop(turn.id).await {
            continue;
        }
        let stopped = turn.into_active_model().finished(
            &ctx.db,
            turns::Status::Failed,
            String::new(),
            turns::M8R_STOPPED.to_string(),
        );
        stopped.await?;
    }
    Ok(())
}

/// The form that starts a session, as a page: with what was sent, and why that started
/// nothing.
async fn form(
    v: &TeraView,
    ctx: &AppContext,
    caller: &Caller,
    params: &Params,
    problem: Option<String>,
) -> Result<Response> {
    let default = agents::Model::default(&ctx.db).await?;
    let chosen = params.agent_id.or(default.map(|agent| agent.id));
    let agents: Vec<Value> = agents::Model::list(&ctx.db)
        .await?
        .iter()
        .map(|agent| json!({ "id": agent.id, "name": agent.name, "selected": Some(agent.id) == chosen }))
        .collect();
    let data = json!({
        "agents": agents,
        "repos": repo_choices(ctx, params.repo_id).await?,
        "prompt": params.prompt,
        "has_problem": problem.is_some(),
        "problem": problem.unwrap_or_default(),
    });
    views::page(
        v,
        ctx,
        caller,
        "agent_sessions/new.html",
        "agent_sessions",
        data,
    )
    .await
}

/// Start a session: with the agent that the form names, or with the default one. The
/// browser goes to the session's page, which shows the answer as it comes.
#[debug_handler]
pub async fn create(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Form(sent): Form<Sent>,
) -> Result<Response> {
    let params = Params::from(sent);
    match begin(&ctx, &params).await? {
        Ok(session) => format::redirect(&format!("/agent_sessions/{}", session.id)),
        Err(problem) => form(&v, &ctx, &caller, &params, Some(problem)).await,
    }
}

/// The session's page: each prompt with its answer, and a box for a reply. `reply` holds a
/// reply that started nothing, with `problem` for why.
async fn page(
    v: &TeraView,
    ctx: &AppContext,
    caller: &Caller,
    id: i64,
    reply: &str,
    problem: Option<String>,
) -> Result<Response> {
    let session = agent_sessions::Model::find(&ctx.db, id).await?;
    let agent = agents::Model::find(&ctx.db, session.agent_id).await?;
    let repo = match session.repo_id {
        Some(id) => repos::Entity::find_by_id(id).one(&ctx.db).await?,
        None => None,
    };
    let turns = turns::Model::of_session(&ctx.db, id).await?;
    let live = turns
        .iter()
        .find(|turn| !turn.is_over())
        .map(|turn| turn.id);
    let data = json!({
        "session": {
            "id": session.id,
            "name": session.name,
            "tool": session.tool,
            "repo": repo.map(|repo| repo.path).unwrap_or_default(),
            "created_at": views::time(&session.created_at),
        },
        "agent": { "id": agent.id, "name": agent.name },
        "turns": turns.iter().map(views::turn).collect::<Vec<_>>(),
        // The turn that the agent is answering, if it is.
        "live": live,
        "reply": reply,
        "has_problem": problem.is_some(),
        "problem": problem.unwrap_or_default(),
    });
    views::page(
        v,
        ctx,
        caller,
        "agent_sessions/show.html",
        "agent_sessions",
        data,
    )
    .await
}

#[debug_handler]
pub async fn show(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<Response> {
    page(&v, &ctx, &caller, id, "", None).await
}

/// Reply in the session. The browser goes back to the session's page.
#[debug_handler]
pub async fn reply(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Form(replied): Form<Replied>,
) -> Result<Response> {
    match answer(&ctx, id, &replied.prompt).await? {
        Ok(_) => format::redirect(&format!("/agent_sessions/{id}")),
        Err(problem) => page(&v, &ctx, &caller, id, &replied.prompt, Some(problem)).await,
    }
}

/// Stop the session's agent. What it said so far stays.
#[debug_handler]
pub async fn stop(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    agent_sessions::Model::find(&ctx.db, id).await?;
    halt(&ctx, id).await?;
    format::redirect(&format!("/agent_sessions/{id}"))
}

#[debug_handler]
pub async fn remove(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<Response> {
    let session = agent_sessions::Model::find(&ctx.db, id).await?;
    match agent_sessions::Model::remove(&ctx.db, id).await? {
        Ok(()) => format::redirect(&format!("/agent_sessions?agent_id={}", session.agent_id)),
        Err(problem) => page(&v, &ctx, &caller, id, "", Some(problem)).await,
    }
}

/// What the list of sessions is asked with.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Listed {
    /// The agent whose sessions to show. A select sends its number as text, and blank for
    /// all.
    agent_id: String,
}

/// The latest sessions, newest first, of every agent or of the one that `agent_id` names.
/// The box at the top starts one with that agent, or with the default one.
#[debug_handler]
pub async fn index(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Query(listed): Query<Listed>,
) -> Result<Response> {
    let chosen = match listed.agent_id.trim().parse::<i64>() {
        Ok(id) => Some(agents::Model::find(&ctx.db, id).await?),
        Err(_) => None,
    };
    let sessions = match &chosen {
        Some(agent) => agent_sessions::Model::of_agent(&ctx.db, agent.id, SESSIONS).await?,
        None => agent_sessions::Model::recent(&ctx.db, SESSIONS).await?,
    };
    let repos = repos::Model::list(&ctx.db).await?;
    let agents = agents::Model::list(&ctx.db).await?;
    let rows: Vec<Value> = sessions
        .iter()
        .map(|listed| {
            let agent = agents.iter().find(|agent| agent.id == listed.0.agent_id);
            let mut row = views::session(listed, &repos);
            row["agent"] = json!(agent.map(|agent| json!({ "id": agent.id, "name": agent.name })));
            row
        })
        .collect();
    let chosen_id = chosen.as_ref().map(|agent| agent.id);
    let choices: Vec<_> = agents
        .iter()
        .map(|agent| json!({ "id": agent.id, "name": agent.name, "selected": Some(agent.id) == chosen_id }))
        .collect();
    let starter = chosen
        .as_ref()
        .or_else(|| agents.iter().find(|agent| agent.default));
    let start = match starter {
        Some(agent) => {
            let repos = repo_choices(&ctx, None).await?;
            Some(views::start(chosen_id, &agent.name, repos, 3))
        }
        None => None,
    };
    let data = json!({ "agents": choices, "sessions": rows, "start": start });
    let template = "agent_sessions/index.html";
    views::page(&v, &ctx, &caller, template, "agent_sessions", data).await
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/agent_sessions")
        .add("/", get(index))
        .add("/", post(create))
        .add("/{id}", get(show))
        .add("/{id}/turns", post(reply))
        .add("/{id}/stop", post(stop))
        .add("/{id}/remove", post(remove))
}
