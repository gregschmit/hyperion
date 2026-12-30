#![allow(clippy::missing_errors_doc)]
use axum::Extension;
use loco_rs::prelude::*;
use serde_json::json;

use crate::{
    initializers::access::Caller,
    models::{
        errors,
        repos::{Git, Model, Params},
        settings as record, Checked,
    },
    settings::Settings,
    terminals, views,
};

/// How m8r uses git for `caller`. Where it manages its account, it clones a repo that has no
/// clone, for who could clone it in a terminal too. Anyone else adds a repo only for a clone
/// that's there: a token for the repos alone brings no project's files to the account.
pub(crate) fn git<'a>(settings: &'a Settings, caller: &Caller) -> Git<'a> {
    Git {
        shell: &settings.shell,
        clones: settings.managed && caller.covers(terminals::RESOURCE),
    }
}

/// The repos' page, with `form` in its form for a new repo, and what's wrong, if something
/// is.
pub(crate) async fn page(
    v: &TeraView,
    ctx: &AppContext,
    caller: &Caller,
    form: &Params,
    problem: Option<String>,
) -> Result<Response> {
    let record = record::Model::get(&ctx.db).await?;
    let settings = Settings::from_context(ctx)?;
    let mut repos = Vec::new();
    for repo in Model::list(&ctx.db).await? {
        let uses = repo.uses(&ctx.db).await?;
        let mut row = views::repo(&repo, uses, &record);
        // How a repo with no clone is: m8r clones it at the next tick, or what's wrong.
        let missing = row["missing"] == json!(true);
        let open = if missing {
            errors::Model::open_of(&ctx.db, &errors::repo(&repo.path)).await?
        } else {
            None
        };
        row["clones"] = json!(missing && settings.managed && repo.clone_from(&record).is_some());
        row["error"] = json!(open.map(|open| open.message).unwrap_or_default());
        repos.push(row);
    }
    let data = json!({
        "repos": repos,
        "repos_dir": record.repos_dir,
        // For this caller, m8r clones a repo that has no clone, and "Clone" opens a
        // terminal that does.
        "can_clone": git(&settings, caller).clones,
        "form": form,
        "has_problem": problem.is_some(),
        "problem": problem.unwrap_or_default(),
    });
    views::page(v, ctx, caller, "repos/index.html", "repos", data).await
}

/// Back to the repos, which say what's wrong if something is.
async fn back<T>(
    v: &TeraView,
    ctx: &AppContext,
    caller: &Caller,
    checked: Checked<T>,
) -> Result<Response> {
    match checked {
        Ok(_) => format::redirect("/repos"),
        Err(problem) => page(v, ctx, caller, &Params::default(), Some(problem)).await,
    }
}

/// The repos that m8r works in: each a clone, and the project on its forge.
#[debug_handler]
pub async fn index(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
) -> Result<Response> {
    page(&v, &ctx, &caller, &Params::default(), None).await
}

#[debug_handler]
pub async fn add(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Form(params): Form<Params>,
) -> Result<Response> {
    let settings = Settings::from_context(&ctx)?;
    match Model::create(&ctx.db, git(&settings, &caller), &params).await? {
        Ok(_) => format::redirect("/repos"),
        Err(problem) => page(&v, &ctx, &caller, &params, Some(problem)).await,
    }
}

#[debug_handler]
pub async fn update(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    Form(params): Form<Params>,
) -> Result<Response> {
    let settings = Settings::from_context(&ctx)?;
    let repo = Model::find(&ctx.db, id).await?;
    back(
        &v,
        &ctx,
        &caller,
        repo.revised(&ctx.db, git(&settings, &caller), &params)
            .await?,
    )
    .await
}

#[debug_handler]
pub async fn remove(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<Response> {
    let repo = Model::find(&ctx.db, id).await?;
    back(&v, &ctx, &caller, repo.removed(&ctx.db).await?).await
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/repos")
        .add("/", get(index))
        .add("/", post(add))
        .add("/{id}", post(update))
        .add("/{id}/remove", post(remove))
}
