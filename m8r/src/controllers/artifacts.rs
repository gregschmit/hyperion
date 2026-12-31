use axum::{extract::DefaultBodyLimit, Extension};
use loco_rs::prelude::*;
use serde::Deserialize;
use serde_json::json;

use crate::{
    initializers::access::Caller,
    models::artifacts::{Model, Owner, Params},
};

// Keep the limit local to publishing. It includes the page, inline images and JSON.
const MAX_BYTES: usize = 8 * 1024 * 1024;

#[debug_handler]
async fn publish(
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Json(params): Json<Params>,
) -> Result<Response> {
    let Caller::Holder { run_id, .. } = caller else {
        return unauthorized("A share link can't publish artifacts.");
    };
    match Model::publish(&ctx.db, run_id, params).await? {
        Ok(saved) => format::json(json!({
            "id": saved.id,
            "name": saved.name,
            "dashboard_id": saved.dashboard_id,
            "agent_task_run_id": saved.agent_task_run_id,
        })),
        Err(why) => bad_request(why),
    }
}

#[derive(Deserialize)]
struct Address {
    dashboard_id: Option<i64>,
    run_id: Option<i64>,
    id: i64,
}

impl Address {
    // The guard admits guests only on GET for their shared run. The owner also
    // scopes the lookup, so the artifact must belong to that run.
    fn owner(&self, caller: &Caller) -> Result<Owner> {
        match (self.dashboard_id, self.run_id) {
            (Some(id), None) => Ok(Owner::Dashboard(id)),
            (None, Some(id)) if matches!(caller, Caller::Guest { run_id, .. } if *run_id == id) => {
                Ok(Owner::Run(id))
            }
            (None, Some(id)) if caller.covers("artifacts") => Ok(Owner::Run(id)),
            _ => not_found(),
        }
    }
}

/// Keep the sandbox even when the reader opens the page in its own tab.
#[debug_handler]
async fn show(
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(address): Path<Address>,
) -> Result<Response> {
    let artifact = Model::find(&ctx.db, address.owner(&caller)?, address.id).await?;
    if artifact.html.is_empty() {
        return not_found();
    }
    format::render()
        .header(
            "content-security-policy",
            "sandbox allow-popups allow-popups-to-escape-sandbox; \
             default-src 'none'; img-src data:; style-src 'unsafe-inline' data:; \
             font-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'self'",
        )
        .header("x-content-type-options", "nosniff")
        .header("referrer-policy", "no-referrer")
        .header("cache-control", "no-store")
        .html(&artifact.html)
}

#[debug_handler]
async fn remove(
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(address): Path<Address>,
) -> Result<Response> {
    if caller.is_guest() {
        return unauthorized("A share link can't remove artifacts.");
    }
    let owner = address.owner(&caller)?;
    Model::remove(&ctx.db, owner, address.id).await?;
    format::redirect(&owner.path())
}

pub fn routes() -> Routes {
    let mut routes = Routes::new().add(
        "/api/artifacts",
        post(publish).layer(DefaultBodyLimit::max(MAX_BYTES)),
    );
    for parent in ["/dashboards/{dashboard_id}", "/agent_task_runs/{run_id}"] {
        let path = format!("{parent}/artifacts/{{id}}");
        routes = routes
            .add(&path, get(show))
            .add(&format!("{path}/remove"), post(remove));
    }
    routes
}
