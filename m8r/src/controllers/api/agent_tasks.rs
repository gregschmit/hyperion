#![allow(clippy::missing_errors_doc)]
use axum::body::Bytes;
use loco_rs::prelude::*;
use serde_json::{json, Map, Value};

use super::saved;
use crate::{
    models::{
        agent_task_runs,
        agent_tasks::{Changes, Model, Params},
    },
    views::api,
};

#[debug_handler]
pub async fn list(State(ctx): State<AppContext>) -> Result<Response> {
    let tasks = Model::list(&ctx.db).await?;
    format::json(tasks.iter().map(api::task).collect::<Vec<_>>())
}

#[debug_handler]
pub async fn show(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    format::json(api::task(&Model::find(&ctx.db, id).await?))
}

#[debug_handler]
pub async fn create(State(ctx): State<AppContext>, Json(params): Json<Params>) -> Result<Response> {
    saved(Model::create(&ctx.db, &params).await?, api::task)
}

#[debug_handler]
pub async fn update(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Json(changes): Json<Changes>,
) -> Result<Response> {
    saved(Model::change(&ctx.db, id, changes).await?, api::task)
}

#[debug_handler]
pub async fn remove(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    saved(Model::remove(&ctx.db, id).await?, |()| json!({}))
}

/// Queue the task's runs now. A body is optional: it can hold the runs' own `prompt`, and
/// the `repos` to run in, which are all of the task's when it names none. The answer is the
/// runs that wait: one for each repo.
#[debug_handler]
pub async fn run(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    body: Bytes,
) -> Result<Response> {
    // The `Json` extractor refuses a request with no body, and "run it" needs none.
    let params = if body.is_empty() {
        agent_task_runs::Params::default()
    } else {
        // An object, and nothing else. Serde would take an array for the fields in their
        // order: `["o/r"]` would be a prompt, for a run in each of the task's repos.
        let _object = axum::Json::<Map<String, Value>>::from_bytes(&body)?;
        axum::Json::<agent_task_runs::Params>::from_bytes(&body)?.0
    };
    saved(Model::run(&ctx.db, id, &params).await?, |queued| {
        json!(queued.iter().map(api::run).collect::<Vec<_>>())
    })
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/api/agent_tasks")
        .add("/", get(list))
        .add("/", post(create))
        .add("/{id}", get(show))
        .add("/{id}", patch(update))
        .add("/{id}", delete(remove))
        .add("/{id}/run", post(run))
}
