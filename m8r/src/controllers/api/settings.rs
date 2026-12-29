#![allow(clippy::missing_errors_doc)]
use axum::http::StatusCode;
use loco_rs::{controller::ErrorDetail, prelude::*};
use serde_json::{Map, Value};

use super::saved;
use crate::{
    models::settings::{Changes, Managed, Model},
    views::api::settings,
};

/// The settings record, without the private key.
#[debug_handler]
pub async fn show(State(ctx): State<AppContext>) -> Result<Response> {
    format::json(settings(&Model::get(&ctx.db).await?))
}

/// Change `username`, `dotfiles_repo` or `repos_dir`: only what's sent. The body is an
/// object, and nothing else: serde would take a list for the fields in their order. A field
/// that m8r doesn't know is refused by its name.
#[debug_handler]
pub async fn update(
    State(ctx): State<AppContext>,
    Json(body): Json<Map<String, Value>>,
) -> Result<Response> {
    let changes: Changes = serde_json::from_value(Value::Object(body)).map_err(|problem| {
        let detail = ErrorDetail::new("Bad Request", problem.to_string());
        Error::CustomError(StatusCode::UNPROCESSABLE_ENTITY, detail)
    })?;
    let managed = Managed::of(&ctx).await?;
    saved(
        Model::change(&ctx.db, managed.as_ref(), changes).await?,
        settings,
    )
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/api/settings")
        .add("/", get(show))
        .add("/", patch(update))
}
