#![allow(clippy::missing_errors_doc)]
use axum::Extension;
use loco_rs::prelude::*;
use serde_json::json;

use crate::{
    initializers::access::Caller,
    models::settings::{Changes, Managed, Model},
    restart::Restart,
    settings::Settings,
    views,
};

/// The Settings page, with what was `typed` in its form, and what's wrong, if something is.
async fn page(
    v: &TeraView,
    ctx: &AppContext,
    caller: &Caller,
    typed: Changes,
    problem: Option<String>,
) -> Result<Response> {
    let record = Model::get(&ctx.db).await?;
    let managed = Managed::of(ctx).await?;
    let data = json!({
        "settings": views::settings(&record, managed.as_ref()),
        "form": {
            "username": typed.username.as_ref().unwrap_or(&record.username),
            "dotfiles_repo": typed.dotfiles_repo.as_ref().unwrap_or(&record.dotfiles_repo),
            "repos_dir": typed.repos_dir.as_ref().unwrap_or(&record.repos_dir),
        },
        "has_problem": problem.is_some(),
        "problem": problem.unwrap_or_default(),
    });
    views::settings_page(v, ctx, caller, "settings/index.html", "/settings", data).await
}

/// The settings record: who m8r is on its host, and the public key of its account.
#[debug_handler]
pub async fn index(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
) -> Result<Response> {
    page(&v, &ctx, &caller, Changes::default(), None).await
}

#[debug_handler]
pub async fn update(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Form(changes): Form<Changes>,
) -> Result<Response> {
    let managed = Managed::of(&ctx).await?;
    match Model::change(&ctx.db, managed.as_ref(), changes.clone()).await? {
        Ok(_) => format::redirect("/settings"),
        Err(problem) => page(&v, &ctx, &caller, changes, Some(problem)).await,
    }
}

/// End the pages' process, for what keeps m8r up to start it again. Not while a run is in
/// progress.
#[debug_handler]
pub async fn restart(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    SharedStore(restart): SharedStore<Restart>,
) -> Result<Response> {
    let settings = Settings::from_context(&ctx)?;
    match restart.ask(&ctx.db, &settings).await? {
        Ok(()) => {
            let key = "settings/restart.html";
            views::settings_page(&v, &ctx, &caller, key, "/settings", json!({})).await
        }
        Err(problem) => page(&v, &ctx, &caller, Changes::default(), Some(problem)).await,
    }
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/settings")
        .add("/", get(index))
        .add("/", post(update))
        .add("/restart", post(restart))
}
