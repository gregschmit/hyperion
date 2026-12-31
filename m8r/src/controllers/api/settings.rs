#![allow(clippy::missing_errors_doc)]
use axum::{http::StatusCode, Extension};
use loco_rs::{controller::ErrorDetail, prelude::*};
use serde_json::{Map, Value};

use crate::{
    initializers::access::{self, Caller},
    models::{
        sessions,
        settings::{Changes, Managed, Model},
    },
    restart::Restart,
    views::api::settings,
};

/// The settings record, without the private key.
#[debug_handler]
pub async fn show(
    State(ctx): State<AppContext>,
    SharedStore(restart): SharedStore<Restart>,
) -> Result<Response> {
    let record = Model::get(&ctx.db).await?;
    format::json(settings(&record, restart.pending()))
}

/// The answer to a body that isn't what a change takes, with why.
fn unreadable(why: &str) -> Error {
    let detail = ErrorDetail::new("Bad Request", why);
    Error::CustomError(StatusCode::UNPROCESSABLE_ENTITY, detail)
}

/// Change `username`, `dotfiles_repo`, `fqdn` or `memory_limit_gb`: only what's sent. The
/// body is an object, and nothing else: serde would take a list for the fields in their
/// order. A field that m8r doesn't know is refused by its name, and so is `repos_dir`,
/// which the dotfiles repo says. A change of what a start applies restarts m8r, unless a
/// run is in progress, and the answer's `restart` says which.
#[debug_handler]
pub async fn update(
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    session: Option<Extension<sessions::Model>>,
    remote: RemoteIP,
    SharedStore(restart): SharedStore<Restart>,
    Json(body): Json<Map<String, Value>>,
) -> Result<Response> {
    // `Changes` takes text for the limit, which is what the page's form sends. Here the
    // limit is a number, or `null`. Serde wouldn't name the field for anything else.
    let limit = body.get("memory_limit_gb");
    if limit.is_some_and(|limit| !limit.is_number() && !limit.is_null()) {
        let why = "`memory_limit_gb` is a number, or null for no value.";
        return Err(unreadable(why));
    }
    let changes: Changes = serde_json::from_value(Value::Object(body))
        .map_err(|problem| unreadable(&problem.to_string()))?;
    let managed = Managed::of(&ctx).await?;
    let saved = match Model::change(&ctx.db, managed.as_ref(), changes).await? {
        Ok(saved) => saved,
        Err(problem) => return bad_request(problem),
    };
    let from = access::address(remote);
    let by = caller.who(session.as_ref().map(|session| &session.0));
    let changed = saved.changed.join(",");
    tracing::info!(%from, by, changed, "The settings were saved");
    let restart = restart.after_save(&ctx, &saved).await?;
    format::json(settings(&saved.record, restart))
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/api/settings")
        .add("/", get(show))
        .add("/", patch(update))
}
