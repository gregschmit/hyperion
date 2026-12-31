#![allow(clippy::missing_errors_doc)]
use axum::Extension;
use loco_rs::prelude::*;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    dotfiles::{self, Account},
    initializers::access::Caller,
    models::{
        agent_sessions, agent_tasks,
        agents::{self, Changes, Params, Tool, EFFORTS},
        repos, settings as record,
    },
    prompts, views,
};

/// How many of an agent's sessions its list shows: the latest.
const SESSIONS: u64 = 200;

/// What an agent's form sends. The box for `default` sends it only when it's checked.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Sent {
    name: String,
    tool: String,
    model: String,
    effort: String,
    prompt: String,
    default: bool,
}

impl From<Sent> for Params {
    fn from(sent: Sent) -> Self {
        Self {
            name: sent.name,
            tool: sent.tool,
            model: sent.model,
            effort: sent.effort,
            prompt: sent.prompt,
            default: sent.default,
        }
    }
}

/// The tools that a form offers for an agent: the ones that the dotfiles repo's `m8r.toml`
/// names, of those that m8r can start. Where the file names none of them, or m8r can't read
/// it, every one that m8r can start.
async fn offered(ctx: &AppContext) -> Result<Vec<Tool>> {
    let record = record::Model::get(&ctx.db).await?;
    let file = dotfiles::file(&record, &Account::of(ctx)?).await;
    let named: Vec<Tool> = file
        .iter()
        .flat_map(|file| file.tools.iter())
        .filter_map(|name| Tool::parse(name))
        .collect();
    if named.is_empty() {
        return Ok(Tool::ALL.to_vec());
    }
    Ok(Tool::ALL
        .into_iter()
        .filter(|tool| named.contains(tool))
        .collect())
}

/// The repos, for a form that asks where a session's agent works.
pub(super) async fn repo_choices(ctx: &AppContext, chosen: Option<i64>) -> Result<Vec<Value>> {
    let repos = repos::Model::list(&ctx.db).await?;
    Ok(repos
        .iter()
        .map(
            |repo| json!({ "id": repo.id, "path": repo.path, "selected": Some(repo.id) == chosen }),
        )
        .collect())
}

/// Each agent: its tool, its model and its effort, and which tasks it's the agent of.
#[debug_handler]
pub async fn index(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
) -> Result<Response> {
    let agents = agents::Model::list(&ctx.db).await?;
    let tasks = agent_tasks::Model::list(&ctx.db).await?;
    let rows: Vec<Value> = agents
        .iter()
        .map(|agent| {
            let of_agent = tasks.iter().filter(|(task, _)| task.agent_id == agent.id);
            let names: Vec<&str> = of_agent.map(|(task, _)| task.name.as_str()).collect();
            views::agent(agent, &names)
        })
        .collect();
    let data = json!({ "agents": rows });
    views::page(&v, &ctx, &caller, "agents/index.html", "agents", data).await
}

/// The form for a new agent (no `id`) or a saved one. A saved one has a box that starts a
/// session with it, as it's saved.
async fn form(
    v: &TeraView,
    ctx: &AppContext,
    caller: &Caller,
    id: Option<i64>,
    form: &Params,
    problem: Option<String>,
) -> Result<Response> {
    // The agent's own tool stays in the list, whatever the file names now.
    let mut tools: Vec<&str> = offered(ctx)
        .await?
        .iter()
        .map(|tool| tool.as_str())
        .collect();
    if !form.tool.is_empty() && !tools.contains(&form.tool.as_str()) {
        tools.push(&form.tool);
    }
    // So does its effort: a tool may know one that the list doesn't have.
    let mut efforts = EFFORTS.to_vec();
    if !form.effort.is_empty() && !efforts.contains(&form.effort.as_str()) {
        efforts.push(&form.effort);
    }
    let variables: Vec<Value> = prompts::AGENT_VARIABLES
        .into_iter()
        .map(|(name, meaning)| json!({ "name": name, "meaning": meaning }))
        .collect();
    // As a session gets it, with a note where what someone types comes.
    let compiled = prompts::compile_session(None, &form.prompt, prompts::TYPED);
    // A session starts with the agent as it's saved, whatever the form holds now.
    let saved = match id {
        Some(id) => Some(agents::Model::find(&ctx.db, id).await?),
        None => None,
    };
    let start = match &saved {
        Some(agent) => {
            let repos = repo_choices(ctx, None).await?;
            json!(views::start(Some(agent.id), &agent.name, repos, 3))
        }
        None => Value::Null,
    };
    let line = Tool::parse(&form.tool).map(|tool| tool.line(&form.model, &form.effort, None));
    let data = json!({
        "is_new": id.is_none(),
        "id": id.unwrap_or_default(),
        "form": form,
        "start": start,
        "line": line.unwrap_or_default(),
        "tools": tools,
        "efforts": efforts,
        "variables": variables,
        "compiles": compiled.is_ok(),
        "compiled": compiled.unwrap_or_else(|problem| problem),
        "has_problem": problem.is_some(),
        "problem": problem.unwrap_or_default(),
    });
    views::page(v, ctx, caller, "agents/form.html", "agents", data).await
}

#[debug_handler]
pub async fn new(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
) -> Result<Response> {
    let starter = Params::starter(&offered(&ctx).await?);
    form(&v, &ctx, &caller, None, &starter, None).await
}

#[debug_handler]
pub async fn create(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Form(sent): Form<Sent>,
) -> Result<Response> {
    let params = Params::from(sent);
    match agents::Model::create(&ctx.db, &params).await? {
        Ok(agent) => format::redirect(&format!("/agents/{}", agent.id)),
        Err(problem) => form(&v, &ctx, &caller, None, &params, Some(problem)).await,
    }
}

#[debug_handler]
pub async fn edit(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<Response> {
    let agent = agents::Model::find(&ctx.db, id).await?;
    let params = Params::changed(&agent, Changes::default());
    form(&v, &ctx, &caller, Some(id), &params, None).await
}

#[debug_handler]
pub async fn update(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Form(sent): Form<Sent>,
) -> Result<Response> {
    let agent = agents::Model::find(&ctx.db, id).await?;
    let params = Params::from(sent);
    match agents::Model::saved(&ctx.db, Some(agent), &params).await? {
        Ok(_) => format::redirect(&format!("/agents/{id}")),
        Err(problem) => form(&v, &ctx, &caller, Some(id), &params, Some(problem)).await,
    }
}

#[debug_handler]
pub async fn remove(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<Response> {
    match agents::Model::remove(&ctx.db, id).await? {
        Ok(()) => format::redirect("/agents"),
        // An agent that a task uses stays, and its page says why.
        Err(problem) => {
            let agent = agents::Model::find(&ctx.db, id).await?;
            let params = Params::changed(&agent, Changes::default());
            form(&v, &ctx, &caller, Some(id), &params, Some(problem)).await
        }
    }
}

/// The agent's sessions, newest first.
#[debug_handler]
pub async fn sessions(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<Response> {
    let agent = agents::Model::find(&ctx.db, id).await?;
    let sessions = agent_sessions::Model::of_agent(&ctx.db, id, SESSIONS).await?;
    let repos = repos::Model::list(&ctx.db).await?;
    let rows: Vec<Value> = sessions
        .iter()
        .map(|session| views::session(session, &repos))
        .collect();
    let choices = repo_choices(&ctx, None).await?;
    let data = json!({
        "agent": { "id": agent.id, "name": agent.name },
        "sessions": rows,
        "start": views::start(Some(agent.id), &agent.name, choices, 3),
    });
    let template = "agent_sessions/index.html";
    views::page(&v, &ctx, &caller, template, "agents", data).await
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/agents")
        .add("/", get(index))
        .add("/", post(create))
        .add("/new", get(new))
        .add("/{id}", get(edit))
        .add("/{id}", post(update))
        .add("/{id}/remove", post(remove))
        .add("/{id}/sessions", get(sessions))
}
