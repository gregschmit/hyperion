#![allow(clippy::missing_errors_doc)]
use axum::{http::StatusCode, Extension};
use loco_rs::{controller::ErrorDetail, prelude::*};
use serde::Deserialize;
use serde_json::json;

use crate::{
    initializers::access::{self, Caller},
    models::{artifacts::Owner, runs, tasks},
    settings::Settings,
    views,
};

/// How many runs the page lists.
const RUNS: u64 = 200;

/// Which runs the list shows.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Listed {
    /// The ids of the runs to show, with commas between them. None: the latest runs.
    id: Option<String>,
}

/// What a run's page is asked with, beside the run.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Shown {
    /// `refused`: someone asked to remove the run, and it had started.
    remove: String,
}

/// The queue and the history. Or the runs that `id` names: the ones that one "Run" made, for
/// which the page says that m8r accepted them.
#[debug_handler]
pub async fn index(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Query(listed): Query<Listed>,
) -> Result<Response> {
    let runs = match &listed.id {
        Some(ids) => {
            let ids = ids.split(',').filter_map(|id| id.trim().parse().ok());
            runs::Model::among(&ctx.db, ids).await?
        }
        None => runs::Model::recent(&ctx.db, RUNS).await?,
    };
    let rows: Vec<_> = runs.iter().map(views::run).collect();
    // A new m8r has nothing to list, so the page says how to set it up.
    let setup = rows.is_empty() && tasks::Model::list(&ctx.db).await?.is_empty();
    let queued = runs::Status::Queued.as_str();
    let data = json!({
        "runs": rows,
        "setup": setup,
        // Where m8r manages its account, the pages set it up.
        "managed": Settings::from_context(&ctx)?.managed,
        "chosen": listed.id.is_some(),
        // Of the chosen runs: how many aren't over, and how many of those wait.
        "unfinished": runs.iter().filter(|run| !run.is_over()).count(),
        "queued": runs.iter().filter(|run| run.status == queued).count(),
    });
    views::page(&v, &ctx, &caller, "runs/index.html", "runs", data).await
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
    let run = runs::Model::find(&ctx.db, id).await?;
    let queued = run.status == runs::Status::Queued.as_str();
    let running = run.status == runs::Status::Running.as_str();
    let mut data = json!({
        "run": views::run(&run),
        "live": !run.is_over(),
        "output_html": views::markdown::render(&run.output),
        // Whoever can ask for a task's runs can take one back while it waits.
        "removable": queued && caller.covers("tasks"),
        // The address keeps `remove=refused` after the run is over. The notice doesn't stay.
        "kept": running && shown.remove == "refused",
    });
    let owner = Owner::Run(run.id);
    if let Caller::Guest { token, .. } = &caller {
        data["artifacts"] = json!(views::artifacts(&ctx.db, owner, Some(token)).await?);
        return views::guest_page(&v, "runs/show.html", data);
    }
    // A runs-only token must not be able to grant itself access to the attachments.
    if caller.covers("artifacts") {
        data["artifacts"] = json!(views::artifacts(&ctx.db, owner, None).await?);
        let (url, until) = access::share_link(&ctx, run.id, access::SHARE_LIMIT.as_secs())?;
        data["share"] = json!({ "url": url, "until": views::time(&until.into()) });
    }
    views::page(&v, &ctx, &caller, "runs/show.html", "runs", data).await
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
    if !caller.covers("tasks") {
        // As the guard answers a token whose scope doesn't cover what it asks for.
        let why = "To remove a run that waits, a token must cover the tasks too.";
        let detail = ErrorDetail::new("forbidden", why);
        return Err(Error::CustomError(StatusCode::FORBIDDEN, detail));
    }
    if runs::Model::remove(&ctx.db, id).await? {
        return format::redirect("/runs");
    }
    // To the run's own address: its page takes itself anew from there while the run goes on.
    format::redirect(&format!("/runs/{id}?remove=refused"))
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/runs", get(index))
        .add("/runs/{id}", get(show))
        .add("/runs/{id}/remove", post(remove))
}
