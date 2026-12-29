#![allow(clippy::missing_errors_doc)]
use axum::Extension;
use loco_rs::prelude::*;
use serde_json::json;

use crate::{
    dotfiles,
    initializers::access::{self, Caller},
    models::{
        sessions,
        settings::{Changes, Limit, Managed, Model},
    },
    restart::{Pending, Restart},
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
    let url = Settings::from_context(ctx)?.url;
    let restart = ctx.shared_store.get::<Restart>();
    let restart = restart.map_or(Pending::No, |restart| restart.pending());
    let limit = match typed.memory_limit_gb {
        Some(typed) => typed.as_ref().map(Limit::text),
        None => record.memory_limit_gb.map(|gb| gb.to_string()),
    };
    let from_file = match &managed {
        Some(managed) => dotfiles::repos_dir(&record, &managed.shell, &managed.home).await,
        None => None,
    };
    let from_file = from_file.is_some();
    let data = json!({
        "settings": views::settings(&record, managed.as_ref(), &url, restart, from_file),
        "form": {
            "username": typed.username.as_ref().unwrap_or(&record.username),
            "dotfiles_repo": typed.dotfiles_repo.as_ref().unwrap_or(&record.dotfiles_repo),
            "repos_dir": typed.repos_dir.as_ref().unwrap_or(&record.repos_dir),
            "fqdn": typed.fqdn.as_ref().unwrap_or(&record.fqdn),
            "memory_limit_gb": limit.unwrap_or_default(),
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

/// The page that a person sees while m8r restarts.
async fn restarting(v: &TeraView, ctx: &AppContext, caller: &Caller) -> Result<Response> {
    let key = "settings/restart.html";
    views::settings_page(v, ctx, caller, key, "/settings", json!({})).await
}

/// Save the form. A change of what a start applies restarts m8r now. While a run is in
/// progress it waits, and the page says so.
#[debug_handler]
pub async fn update(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    session: Option<Extension<sessions::Model>>,
    remote: RemoteIP,
    SharedStore(restart): SharedStore<Restart>,
    Form(changes): Form<Changes>,
) -> Result<Response> {
    let managed = Managed::of(&ctx).await?;
    let saved = match Model::change(&ctx.db, managed.as_ref(), changes.clone()).await? {
        Ok(saved) => saved,
        Err(problem) => return page(&v, &ctx, &caller, changes, Some(problem)).await,
    };
    let from = access::address(remote);
    let by = caller.who(session.as_ref().map(|session| &session.0));
    let changed = saved.changed.join(",");
    tracing::info!(%from, by, changed, "The settings were saved");
    match restart.after_save(&ctx, &saved).await? {
        Pending::Now => restarting(&v, &ctx, &caller).await,
        Pending::No | Pending::Waits => format::redirect("/settings"),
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
        Ok(()) => restarting(&v, &ctx, &caller).await,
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
