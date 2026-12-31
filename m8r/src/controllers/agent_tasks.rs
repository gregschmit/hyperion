#![allow(clippy::missing_errors_doc)]
use axum::Extension;
use loco_rs::prelude::*;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    initializers::access::Caller,
    models::{
        agent_task_runs,
        agent_tasks::{self, Items, Params},
        agents,
        git_items::Action,
        repos, settings as record,
    },
    prompts,
    settings::Settings,
    views,
};

/// How many of a task's runs its list shows: the latest.
const RUNS: u64 = 200;

/// What a task's form sends. A repo's checkbox sends `repos` once, so a form can send it
/// several times, and its number is text. The box for `enabled` sends it only when it's
/// checked.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Sent {
    name: String,
    category: String,
    action: Option<String>,
    max_items: String,
    repos: Vec<String>,
    schedule: String,
    enabled: bool,
    agent_id: String,
    prompt: String,
}

impl Sent {
    /// What was sent, as a task takes it, and what's wrong with the number, if it isn't
    /// one.
    fn params(self) -> (Params, Option<String>) {
        let max_items = match self.max_items.trim() {
            "" => Ok(0),
            text => text.parse(),
        };
        let problem = max_items
            .is_err()
            .then(|| "Max items is a whole number: 0 for all of them.".to_string());
        let params = Params {
            name: self.name,
            category: self.category,
            action: self.action.unwrap_or_else(|| "all".to_string()),
            max_items: max_items.unwrap_or_default(),
            repos: self.repos.join("\n").as_str().into(),
            schedule: self.schedule.as_str().into(),
            enabled: self.enabled,
            // No agent chosen is no agent, which the task says when it's saved.
            agent_id: self.agent_id.trim().parse().unwrap_or_default(),
            prompt: self.prompt,
        };
        (params, problem)
    }
}

/// What "Run" sends from its form. A repo's checkbox sends `repos` once, so a form can send it
/// several times, or not at all.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Asked {
    prompt: String,
    repos: Vec<String>,
}

impl Asked {
    /// What was sent, as a task takes it. The form always chooses: no box checked is no repo,
    /// and not all of them.
    fn params(self) -> agent_task_runs::Params {
        agent_task_runs::Params {
            prompt: self.prompt,
            repos: Some(self.repos.join("\n").as_str().into()),
        }
    }
}

/// When each task runs, where, with which agent, and with which prompt.
#[debug_handler]
pub async fn index(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
) -> Result<Response> {
    let record = record::Model::get(&ctx.db).await?;
    let tasks = agent_tasks::Model::list(&ctx.db).await?;
    let agents = agents::Model::list(&ctx.db).await?;
    let rows: Vec<_> = tasks
        .iter()
        .map(|task| views::task(task, &agents))
        .collect();
    // "Run" asks first, in a dialog that's on the page for each task.
    let nothing = agent_task_runs::Params::default();
    let run_forms: Vec<_> = tasks
        .iter()
        .map(|task| views::run_form(&record, task, &nothing))
        .collect();
    let data = json!({
        "tasks": rows,
        "run_forms": run_forms,
        // A new m8r has nothing to do, so the page says how to set it up.
        "setup": tasks.is_empty(),
        // Where m8r manages its account, the pages set it up.
        "managed": Settings::from_context(&ctx)?.managed,
    });
    views::page(
        &v,
        &ctx,
        &caller,
        "agent_tasks/index.html",
        "agent_tasks",
        data,
    )
    .await
}

/// The form for a new task (no `id`) or a saved one, with the prompt compiled as a run would
/// get it now in the first of its repos. A saved one has "Run" too, with what that asks.
async fn form(
    v: &TeraView,
    ctx: &AppContext,
    caller: &Caller,
    id: Option<i64>,
    form: &Params,
    problem: Option<String>,
) -> Result<Response> {
    let record = record::Model::get(&ctx.db).await?;
    let known = repos::Model::list(&ctx.db).await?;
    let chosen: Vec<&repos::Model> = form
        .repos
        .iter()
        .filter_map(|path| known.iter().find(|repo| repo.is_at(&record, path)))
        .collect();
    let repos: Vec<Value> = known
        .iter()
        .map(|repo| {
            let checked = chosen.iter().any(|it| it.id == repo.id);
            json!({ "path": repo.path, "checked": checked })
        })
        .collect();
    let choices: Vec<Value> = Items::CHOICES
        .into_iter()
        .map(|items| {
            let name = match items {
                Items::None => "none",
                _ => items.as_str(),
            };
            let actions = Action::ALL
                .into_iter()
                .filter(|action| items.action(action.as_str()).is_ok())
                .map(Action::as_str)
                .collect::<Vec<_>>()
                .join(",");
            json!({ "value": items.as_str(), "name": name, "actions": actions })
        })
        .collect();
    let variables: Vec<Value> = prompts::VARIABLES
        .into_iter()
        .map(|(name, meaning)| json!({ "name": name, "meaning": meaning }))
        .collect();
    // With the git items as they are now, in the first repo that the form names. The variable's
    // own name stands for a run's prompt, so the text shows where one goes.
    let shown = chosen.first().copied();
    let compiled = form.compile(&ctx.db, shown, prompts::RUN_PROMPT).await?;
    // "Run" starts the task as it's saved, whatever the form holds now.
    let saved = match id {
        Some(id) => Some(agent_tasks::Model::find(&ctx.db, id).await?),
        None => None,
    };
    let run_form = saved
        .as_ref()
        .map(|saved| views::run_form(&record, saved, &agent_task_runs::Params::default()));
    let agents: Vec<Value> = agents::Model::list(&ctx.db)
        .await?
        .iter()
        .map(|agent| {
            json!({
                "id": agent.id,
                "name": agent.name,
                "selected": agent.id == form.agent_id,
            })
        })
        .collect();
    let data = json!({
        "is_new": id.is_none(),
        "id": id.unwrap_or_default(),
        "form": form,
        "agents": agents,
        "run_form": run_form,
        "repos": repos,
        "choices": choices,
        "actions": Action::ALL.map(Action::as_str),
        "variables": variables,
        "run_prompt": prompts::RUN_PROMPT,
        "compiled_in": shown.map(|repo| repo.path.as_str()).unwrap_or_default(),
        "compiles": compiled.is_ok(),
        "compiled": compiled.unwrap_or_else(|problem| problem),
        "has_problem": problem.is_some(),
        "problem": problem.unwrap_or_default(),
    });
    views::page(v, ctx, caller, "agent_tasks/form.html", "agent_tasks", data).await
}

#[debug_handler]
pub async fn new(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
) -> Result<Response> {
    let agent = agents::Model::default(&ctx.db).await?;
    let starter = Params::starter(agent.as_ref());
    form(&v, &ctx, &caller, None, &starter, None).await
}

#[debug_handler]
pub async fn create(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    axum_extra::extract::Form(sent): axum_extra::extract::Form<Sent>,
) -> Result<Response> {
    let (params, problem) = sent.params();
    if problem.is_some() {
        return form(&v, &ctx, &caller, None, &params, problem).await;
    }
    match agent_tasks::Model::create(&ctx.db, &params).await? {
        Ok(_) => format::redirect("/agent_tasks"),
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
    let task = agent_tasks::Model::find(&ctx.db, id).await?;
    let params = Params::changed(&task, agent_tasks::Changes::default());
    form(&v, &ctx, &caller, Some(id), &params, None).await
}

#[debug_handler]
pub async fn update(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    axum_extra::extract::Form(sent): axum_extra::extract::Form<Sent>,
) -> Result<Response> {
    let (task, _) = agent_tasks::Model::find(&ctx.db, id).await?;
    let (params, problem) = sent.params();
    if problem.is_some() {
        return form(&v, &ctx, &caller, Some(id), &params, problem).await;
    }
    match task.revised(&ctx.db, &params).await? {
        Ok(_) => format::redirect(&format!("/agent_tasks/{id}")),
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
    match agent_tasks::Model::remove(&ctx.db, id).await? {
        Ok(()) => format::redirect("/agent_tasks"),
        // A task with a run in progress stays, and its page says why.
        Err(problem) => {
            let task = agent_tasks::Model::find(&ctx.db, id).await?;
            let params = Params::changed(&task, agent_tasks::Changes::default());
            form(&v, &ctx, &caller, Some(id), &params, Some(problem)).await
        }
    }
}

/// Turn the task on: it runs at its times again.
#[debug_handler]
pub async fn enable(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    agent_tasks::Model::switch(&ctx.db, id, true).await?;
    format::redirect("/agent_tasks")
}

/// Turn the task off: it starts nothing at its times, and its runs that wait are dropped.
#[debug_handler]
pub async fn disable(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    agent_tasks::Model::switch(&ctx.db, id, false).await?;
    format::redirect("/agent_tasks")
}

/// What "Run" asks of task `id`, as a page: `params` hold what was sent, and `problem` says
/// why that queued nothing.
async fn run_form(
    v: &TeraView,
    ctx: &AppContext,
    caller: &Caller,
    id: i64,
    params: &agent_task_runs::Params,
    problem: Option<String>,
) -> Result<Response> {
    let record = record::Model::get(&ctx.db).await?;
    let task = agent_tasks::Model::find(&ctx.db, id).await?;
    let data = json!({
        "run_form": views::run_form(&record, &task, params),
        "has_problem": problem.is_some(),
        "problem": problem.unwrap_or_default(),
    });
    views::page(v, ctx, caller, "agent_tasks/run.html", "agent_tasks", data).await
}

/// "Run" asks first: for the runs' own prompt, and which of the task's repos they start in.
/// This is its form as a page of its own. The dialog on the tasks' pages is the same form,
/// shown in place.
#[debug_handler]
pub async fn ask(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<Response> {
    run_form(
        &v,
        &ctx,
        &caller,
        id,
        &agent_task_runs::Params::default(),
        None,
    )
    .await
}

/// Queue the task's runs now: someone asked. The answer goes where the runs are, and that
/// page says that m8r accepted them: the run's own page for one run, and a list of them for
/// several.
#[debug_handler]
pub async fn run(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    axum_extra::extract::Form(asked): axum_extra::extract::Form<Asked>,
) -> Result<Response> {
    let params = asked.params();
    match agent_tasks::Model::run(&ctx.db, id, &params).await? {
        Ok(queued) => match queued.as_slice() {
            [run] => format::redirect(&format!("/agent_task_runs/{}", run.id)),
            runs => {
                let ids: Vec<_> = runs.iter().map(|run| run.id.to_string()).collect();
                format::redirect(&format!("/agent_tasks/{id}/runs?id={}", ids.join(",")))
            }
        },
        Err(problem) => run_form(&v, &ctx, &caller, id, &params, Some(problem)).await,
    }
}

/// Which of a task's runs its list shows.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Listed {
    /// The ids of the runs to show, with commas between them. None: the latest runs.
    id: Option<String>,
}

/// The task's runs: the ones that wait, and its history. Or the ones that `id` names: the
/// runs that one "Run" made, for which the page says that m8r accepted them.
#[debug_handler]
pub async fn runs(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Query(listed): Query<Listed>,
) -> Result<Response> {
    let (task, _) = agent_tasks::Model::find(&ctx.db, id).await?;
    let runs = match &listed.id {
        Some(ids) => {
            let ids = ids.split(',').filter_map(|id| id.trim().parse().ok());
            let named = agent_task_runs::Model::among(&ctx.db, ids).await?;
            named
                .into_iter()
                .filter(|run| run.agent_task_id == id)
                .collect()
        }
        None => agent_task_runs::Model::of_task(&ctx.db, id, RUNS).await?,
    };
    let rows: Vec<_> = runs.iter().map(views::run).collect();
    let queued = agent_task_runs::Status::Queued.as_str();
    let data = json!({
        "task": { "id": task.id, "name": task.name },
        "runs": rows,
        "chosen": listed.id.is_some(),
        // Of the chosen runs: how many aren't over, and how many of those wait.
        "unfinished": runs.iter().filter(|run| !run.is_over()).count(),
        "queued": runs.iter().filter(|run| run.status == queued).count(),
    });
    let template = "agent_task_runs/index.html";
    views::page(&v, &ctx, &caller, template, "agent_tasks", data).await
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/agent_tasks")
        .add("/", get(index))
        .add("/", post(create))
        .add("/new", get(new))
        .add("/{id}", get(edit))
        .add("/{id}", post(update))
        .add("/{id}/enable", post(enable))
        .add("/{id}/disable", post(disable))
        .add("/{id}/remove", post(remove))
        .add("/{id}/run", get(ask))
        .add("/{id}/run", post(run))
        .add("/{id}/runs", get(runs))
}
