#![allow(clippy::missing_errors_doc)]
use loco_rs::prelude::*;
use serde_json::json;

use super::saved;
use crate::{
    models::agents::{Changes, Model, Params},
    views::api,
};

#[debug_handler]
pub async fn list(State(ctx): State<AppContext>) -> Result<Response> {
    let agents = Model::list(&ctx.db).await?;
    format::json(agents.iter().map(api::agent).collect::<Vec<_>>())
}

#[debug_handler]
pub async fn show(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    format::json(api::agent(&Model::find(&ctx.db, id).await?))
}

#[debug_handler]
pub async fn create(State(ctx): State<AppContext>, Json(params): Json<Params>) -> Result<Response> {
    saved(Model::create(&ctx.db, &params).await?, api::agent)
}

#[debug_handler]
pub async fn update(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Json(changes): Json<Changes>,
) -> Result<Response> {
    saved(Model::change(&ctx.db, id, changes).await?, api::agent)
}

#[debug_handler]
pub async fn remove(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    saved(Model::remove(&ctx.db, id).await?, |()| json!({}))
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/api/agents")
        .add("/", get(list))
        .add("/", post(create))
        .add("/{id}", get(show))
        .add("/{id}", patch(update))
        .add("/{id}", delete(remove))
}
