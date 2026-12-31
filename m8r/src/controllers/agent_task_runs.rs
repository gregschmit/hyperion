#![allow(clippy::missing_errors_doc)]
use axum::{http::StatusCode, Extension};
use loco_rs::{controller::ErrorDetail, prelude::*};
use serde::Deserialize;
use serde_json::json;

use crate::{
    initializers::access::{self, Caller},
    models::{agent_task_runs, artifacts::Owner},
    views,
};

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
    views::page(&v, &ctx, &caller, template, "agent_tasks", data).await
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
        return format::redirect(&format!("/agent_tasks/{}/runs", run.agent_task_id));
    }
    // To the run's own address: its page takes itself anew from there while the run goes on.
    format::redirect(&format!("/agent_task_runs/{id}?remove=refused"))
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/agent_task_runs/{id}", get(show))
        .add("/agent_task_runs/{id}/remove", post(remove))
}
