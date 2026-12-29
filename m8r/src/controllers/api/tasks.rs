#![allow(clippy::missing_errors_doc)]
use loco_rs::prelude::*;

use super::saved;
use crate::{
    models::{
        runs,
        tasks::{Changes, Model, Params},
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
    Model::remove(&ctx.db, id).await?;
    format::empty_json()
}

/// Queue the task's runs now. The answer is the runs that wait: one for each repo.
#[debug_handler]
pub async fn run(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    let (task, repos) = Model::find(&ctx.db, id).await?;
    let queued = runs::Model::queue(&ctx.db, &task, &repos).await?;
    format::json(queued.iter().map(api::run).collect::<Vec<_>>())
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/api/tasks")
        .add("/", get(list))
        .add("/", post(create))
        .add("/{id}", get(show))
        .add("/{id}", patch(update))
        .add("/{id}", delete(remove))
        .add("/{id}/run", post(run))
}
