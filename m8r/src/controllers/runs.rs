#![allow(clippy::missing_errors_doc)]
use axum::Extension;
use loco_rs::prelude::*;
use serde_json::json;

use crate::{
    initializers::access::{self, Caller},
    models::{artifacts::Owner, runs, schedules},
    views,
};

/// How many runs the page lists.
const RUNS: u64 = 200;

/// The queue and the history.
#[debug_handler]
pub async fn index(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
) -> Result<Response> {
    let recent = runs::Model::recent(&ctx.db, RUNS).await?;
    let rows: Vec<_> = recent.iter().map(views::run).collect();
    // A new m8r has nothing to list, so the page says how to set it up.
    let setup = rows.is_empty() && schedules::Model::list(&ctx.db).await?.is_empty();
    let data = json!({ "runs": rows, "setup": setup });
    views::page(&v, &ctx, &caller, "runs/index.html", "runs", data).await
}

/// Show the run's command, prompt, output and attachments. The page refreshes the
/// report and artifacts when a live run finishes, including for guests.
#[debug_handler]
pub async fn show(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<Response> {
    let run = runs::Model::find(&ctx.db, id).await?;
    let mut data = json!({
        "run": views::run(&run),
        "live": !run.is_over(),
        "output_html": views::markdown::render(&run.output),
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

pub fn routes() -> Routes {
    Routes::new()
        .add("/runs", get(index))
        .add("/runs/{id}", get(show))
}
