#![allow(clippy::missing_errors_doc)]
use axum::Extension;
use loco_rs::prelude::*;

use super::saved;
use crate::{
    controllers::repos::git,
    initializers::access::Caller,
    models::repos::{Changes, Model, Params},
    settings::Settings,
    views::api::repo,
};

#[debug_handler]
pub async fn list(State(ctx): State<AppContext>) -> Result<Response> {
    let repos = Model::list(&ctx.db).await?;
    format::json(repos.iter().map(repo).collect::<Vec<_>>())
}

#[debug_handler]
pub async fn show(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    format::json(repo(&Model::find(&ctx.db, id).await?))
}

/// Add a repo. With no URL, m8r reads the project from the clone, and with no path, the path
/// is the project's. Where m8r clones for the caller (see `git`), the clone needn't be
/// there: m8r clones the project that the URL names.
#[debug_handler]
pub async fn create(
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Json(params): Json<Params>,
) -> Result<Response> {
    let settings = Settings::from_context(&ctx)?;
    let git = git(&settings, &caller);
    saved(Model::create(&ctx.db, git, &params).await?, repo)
}

#[debug_handler]
pub async fn update(
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Json(changes): Json<Changes>,
) -> Result<Response> {
    let settings = Settings::from_context(&ctx)?;
    let git = git(&settings, &caller);
    saved(Model::change(&ctx.db, git, id, changes).await?, repo)
}

/// Remove it, unless a watchlist item is in it or a task runs in it.
#[debug_handler]
pub async fn remove(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    let found = Model::find(&ctx.db, id).await?;
    match found.removed(&ctx.db).await? {
        Ok(()) => format::empty_json(),
        Err(problem) => bad_request(problem),
    }
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/api/repos")
        .add("/", get(list))
        .add("/", post(create))
        .add("/{id}", get(show))
        .add("/{id}", patch(update))
        .add("/{id}", delete(remove))
}
