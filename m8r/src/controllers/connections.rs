//! The connections: the OAuth clients that the owner let use the MCP endpoint. The owner
//! makes one on the consent page (see `controllers::oauth`), and ends it here.

#![allow(clippy::missing_errors_doc)]

use axum::Extension;
use loco_rs::prelude::*;
use serde_json::json;

use super::oauth::Addresses;
use crate::{
    initializers::access::{self, Caller},
    models::{
        connections::{self, Model},
        sessions,
    },
    views,
};

#[debug_handler]
pub async fn index(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
) -> Result<Response> {
    let listed = Model::list(&ctx.db).await?;
    let connections: Vec<_> = listed
        .iter()
        .map(|(connection, client)| {
            json!({
                "id": connection.id,
                "client_name": client.client_name,
                // Of the client's document: who the client is.
                "host": client.host(),
                "redirect_uri": connection.redirect_uri,
                "scope": connection.scope.replace(',', ", "),
                "created_at": views::time(&connection.created_at),
                "last_used_at": connection.last_used_at.as_ref().map(views::time),
            })
        })
        .collect();
    let data = json!({
        "connections": connections,
        "resource": Addresses::from_context(&ctx)?.resource(),
        "days": connections::REFRESH_LIFETIME.num_days(),
    });
    views::settings_page(
        &v,
        &ctx,
        &caller,
        "connections/index.html",
        "/connections",
        data,
    )
    .await
}

#[debug_handler]
pub async fn revoke(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Extension(caller): Extension<Caller>,
    session: Option<Extension<sessions::Model>>,
    remote: RemoteIP,
) -> Result<Response> {
    Model::revoke(&ctx.db, id).await?;
    let from = access::address(remote);
    let by = caller.who(session.as_ref().map(|session| &session.0));
    tracing::info!(%from, by, connection_id = id, "A connection was revoked");
    format::redirect("/connections")
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/connections")
        .add("/", get(index))
        .add("/{id}/revoke", post(revoke))
}
