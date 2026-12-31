#![allow(clippy::missing_errors_doc)]
use axum::{http::StatusCode, Extension};
use loco_rs::{controller::ErrorDetail, prelude::*};
use serde::Deserialize;
use serde_json::json;

use crate::{
    initializers::access::{self, Caller},
    models::{agent_task_runs, agent_tasks, agents, artifacts::Owner},
    views,
};

/// How many runs the list shows: the latest.
const RUNS: u64 = 200;

/// What a run's page is asked with, beside the run.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Shown {
    /// `refused`: someone asked to remove the run, and it had started.
    remove: String,
}

/// Show the run's command, prompt, input, output and attachments. The page refreshes the
/// report and artifacts when a live run finishes, including for guests.
#[debug_handler]
pub async fn show(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Query(shown): Query<Shown>,
) -> Result<Response> {
    let run = agent_task_runs::Model::find(&ctx.db, id).await?;
    let queued = run.status == agent_task_runs::Status::Queued.as_str();
    let running = run.status == agent_task_runs::Status::Running.as_str();
    let mut data = json!({
        "run": views::run(&run),
        "live": !run.is_over(),
        "output_html": views::markdown::render(&run.output),
        // Whoever can ask for a task's runs can take one back while it waits.
        "removable": queued && caller.covers("agent_tasks"),
        // The address keeps `remove=refused` after the run is over. The notice doesn't stay.
        "kept": running && shown.remove == "refused",
    });
    let owner = Owner::Run(run.id);
    if let Caller::Guest { token, .. } = &caller {
        data["artifacts"] = json!(views::artifacts(&ctx.db, owner, Some(token)).await?);
        return views::guest_page(&v, "agent_task_runs/show.html", data);
    }
    // A runs-only token must not be able to grant itself access to the attachments.
    if caller.covers("artifacts") {
        data["artifacts"] = json!(views::artifacts(&ctx.db, owner, None).await?);
        let (url, until) = access::share_link(&ctx, run.id, access::SHARE_LIMIT.as_secs())?;
        data["share"] = json!({ "url": url, "until": views::time(&until.into()) });
    }
    let template = "agent_task_runs/show.html";
    views::page(&v, &ctx, &caller, template, "agent_task_runs", data).await
}

/// Take back a run that waits, so that it never starts. That undoes a task's "Run", so the
/// caller must cover the tasks too. A run that has started stays: the browser goes to its
/// page, which says so while the run is in progress.
#[debug_handler]
pub async fn remove(
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<Response> {
    if !caller.covers("agent_tasks") {
        // As the guard answers a token whose scope doesn't cover what it asks for.
        let why = "To remove a run that waits, a token must cover the tasks too.";
        let detail = ErrorDetail::new("forbidden", why);
        return Err(Error::CustomError(StatusCode::FORBIDDEN, detail));
    }
    let run = agent_task_runs::Model::find(&ctx.db, id).await?;
    if agent_task_runs::Model::remove(&ctx.db, id).await? {
        let task = run.agent_task_id;
        return format::redirect(&format!("/agent_task_runs?agent_task_id={task}"));
    }
    // To the run's own address: its page takes itself anew from there while the run goes on.
    format::redirect(&format!("/agent_task_runs/{id}?remove=refused"))
}

/// What the list of runs is asked with.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Listed {
    /// The task whose runs to show. A select sends its number as text, and blank for all.
    agent_task_id: String,
    /// The ids of the runs to show, with commas between them. None: the latest runs.
    id: Option<String>,
}

/// The runs: the ones that wait, and the history, of every task or of the one that
/// `agent_task_id` names. Or the ones that `id` names: the runs that one "Run" made, for
/// which the page says that m8r accepted them.
#[debug_handler]
pub async fn index(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Query(listed): Query<Listed>,
) -> Result<Response> {
    let task = match listed.agent_task_id.trim().parse::<i64>() {
        Ok(id) => Some(agent_tasks::Model::find(&ctx.db, id).await?.0),
        Err(_) => None,
    };
    let of_task = |run: &agent_task_runs::Model| {
        let task = task.as_ref();
        task.is_none_or(|task| run.agent_task_id == task.id)
    };
    let runs: Vec<_> = match (&listed.id, &task) {
        (Some(ids), _) => {
            let ids = ids.split(',').filter_map(|id| id.trim().parse().ok());
            let named = agent_task_runs::Model::among(&ctx.db, ids).await?;
            named.into_iter().filter(of_task).collect()
        }
        (None, Some(task)) => agent_task_runs::Model::of_task(&ctx.db, task.id, RUNS).await?,
        (None, None) => agent_task_runs::Model::recent(&ctx.db, RUNS).await?,
    };
    // A run's row names its task's agent. The run's page has the command that ran.
    let tasks = agent_tasks::Model::list(&ctx.db).await?;
    let agents = agents::Model::list(&ctx.db).await?;
    let agent_of = |run: &agent_task_runs::Model| {
        let (task, _) = tasks
            .iter()
            .find(|(task, _)| task.id == run.agent_task_id)?;
        agents.iter().find(|agent| agent.id == task.agent_id)
    };
    let rows: Vec<_> = runs
        .iter()
        .map(|run| {
            let mut row = views::run(run);
            row["agent"] =
                json!(agent_of(run).map(|agent| json!({"id": agent.id, "name": agent.name})));
            row
        })
        .collect();
    let chosen = task.as_ref().map(|task| task.id);
    let choices: Vec<_> = tasks
        .iter()
        .map(|(task, _)| json!({ "id": task.id, "name": task.name, "selected": Some(task.id) == chosen }))
        .collect();
    let queued = agent_task_runs::Status::Queued.as_str();
    let data = json!({
        "task": task.as_ref().map(|task| json!({ "id": task.id, "name": task.name })),
        "tasks": choices,
        "runs": rows,
        "chosen": listed.id.is_some(),
        // Of the chosen runs: how many aren't over, and how many of those wait.
        "unfinished": runs.iter().filter(|run| !run.is_over()).count(),
        "queued": runs.iter().filter(|run| run.status == queued).count(),
    });
    let template = "agent_task_runs/index.html";
    views::page(&v, &ctx, &caller, template, "agent_task_runs", data).await
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/agent_task_runs", get(index))
        .add("/agent_task_runs/{id}", get(show))
        .add("/agent_task_runs/{id}/remove", post(remove))
}
