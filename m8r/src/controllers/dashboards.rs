use axum::Extension;
use loco_rs::prelude::*;
use serde::Deserialize;
use serde_json::json;

use crate::{
    initializers::access::Caller,
    models::{agents, artifacts::Owner, dashboards::Model},
    views,
};

async fn page(
    v: &TeraView,
    ctx: &AppContext,
    caller: &Caller,
    selected: Option<i64>,
    problem: Option<String>,
) -> Result<Response> {
    let boards = Model::list(&ctx.db).await?;
    let current = match selected {
        Some(id) => Some(
            boards
                .iter()
                .find(|board| board.id == id)
                .ok_or(Error::NotFound)?,
        ),
        None => boards.first(),
    };
    let artifacts = match current {
        Some(board) => views::artifacts(&ctx.db, Owner::Dashboard(board.id), None).await?,
        None => Vec::new(),
    };
    let tabs: Vec<_> = boards
        .iter()
        .map(|board| {
            json!({
                "id": board.id,
                "name": board.name,
                "selected": current.is_some_and(|one| one.id == board.id),
            })
        })
        .collect();
    // The box at the top starts a session with the default agent, if m8r has one.
    let agent = agents::Model::default(&ctx.db).await?;
    let start = agent.map(|agent| views::start(None, &agent.name, Vec::new(), 2));
    let data = json!({
        "start": start,
        "dashboards": tabs,
        "current": current.map(|board| board.id),
        "artifacts": artifacts,
        "problem": problem,
    });
    views::page(v, ctx, caller, "dashboards/index.html", "home", data).await
}

#[debug_handler]
async fn index(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
) -> Result<Response> {
    page(&v, &ctx, &caller, None, None).await
}

#[debug_handler]
async fn show(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<Response> {
    page(&v, &ctx, &caller, Some(id), None).await
}

#[derive(Deserialize)]
struct NewDashboard {
    name: String,
}

#[debug_handler]
async fn create(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Form(form): Form<NewDashboard>,
) -> Result<Response> {
    match Model::open(&ctx.db, &form.name).await? {
        Ok(board) => format::redirect(&format!("/dashboards/{}", board.id)),
        Err(why) => page(&v, &ctx, &caller, None, Some(why)).await,
    }
}

#[debug_handler]
async fn remove(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    Model::remove(&ctx.db, id).await?;
    format::redirect("/")
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/", get(index))
        .add("/dashboards", get(index))
        .add("/dashboards", post(create))
        .add("/dashboards/{id}", get(show))
        .add("/dashboards/{id}/remove", post(remove))
}
