#![allow(clippy::missing_errors_doc)]
use loco_rs::prelude::*;

use super::saved;
use crate::{
    models::git_items::{Changes, Criteria, Model, Params},
    views::api::git_item,
};

#[debug_handler]
pub async fn list(
    State(ctx): State<AppContext>,
    Query(criteria): Query<Criteria>,
) -> Result<Response> {
    let filter = match criteria.checked() {
        Ok(filter) => filter,
        Err(problem) => return bad_request(problem),
    };
    let items = Model::list(&ctx.db, filter).await?;
    format::json(items.iter().map(git_item).collect::<Vec<_>>())
}

#[debug_handler]
pub async fn show(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    format::json(git_item(&Model::find(&ctx.db, id).await?))
}

/// Add an item, or change the one that has this URL.
#[debug_handler]
pub async fn create(State(ctx): State<AppContext>, Json(params): Json<Params>) -> Result<Response> {
    saved(Model::create(&ctx.db, &params).await?, git_item)
}

#[debug_handler]
pub async fn update(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Json(changes): Json<Changes>,
) -> Result<Response> {
    saved(Model::change(&ctx.db, id, changes).await?, git_item)
}

#[debug_handler]
pub async fn remove(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    Model::remove(&ctx.db, id).await?;
    format::empty_json()
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/api/git_items")
        .add("/", get(list))
        .add("/", post(create))
        .add("/{id}", get(show))
        .add("/{id}", patch(update))
        .add("/{id}", delete(remove))
}
