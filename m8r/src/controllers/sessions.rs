//! The sessions: the browsers that are signed in. The Passkeys page lists them, and ends
//! one here, or all of them. Only a session does that (see `initializers::access`).

#![allow(clippy::missing_errors_doc)]

use axum::{http::HeaderMap, Extension};
use loco_rs::prelude::*;

use crate::{
    initializers::access,
    models::{sessions::Model, sign_in_codes},
};

/// End one session. A browser that ends its own signs out.
#[debug_handler]
pub async fn end(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Extension(session): Extension<Model>,
    headers: HeaderMap,
    remote: RemoteIP,
) -> Result<Response> {
    let from = access::address(remote);
    if id == session.id {
        let session = access::end_session(&ctx, &headers).await?;
        tracing::info!(%from, session_id = id, "A session ended: it signed out");
        return Ok((session, format::redirect("/")?).into_response());
    }
    Model::end(&ctx.db, id).await?;
    let by = format!("session {}", session.id);
    tracing::info!(%from, by, session_id = id, "A session ended: another session ended it");
    access::session_ended(&ctx);
    format::redirect("/passkeys")
}

/// Sign out everywhere: end every session, this browser's too, and every sign-in code that's
/// out. A session that someone doubts may have made one.
#[debug_handler]
pub async fn end_all(
    State(ctx): State<AppContext>,
    Extension(session): Extension<Model>,
    headers: HeaderMap,
    remote: RemoteIP,
) -> Result<Response> {
    // Together: a code that someone types now finds no row, or its session ends with the
    // rest (see `sign_in_codes::Model::sign_in`).
    let txn = ctx.db.begin().await?;
    sign_in_codes::Model::end_all(&txn).await?;
    Model::end_all(&txn).await?;
    txn.commit().await?;
    let from = access::address(remote);
    let by = format!("session {}", session.id);
    let what = "Every session ended, and every sign-in code: one signed out everywhere";
    tracing::info!(%from, by, "{what}");
    access::session_ended(&ctx);
    let session = access::end_session(&ctx, &headers).await?;
    Ok((session, format::redirect("/")?).into_response())
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/sessions")
        .add("/end", post(end_all))
        .add("/{id}/end", post(end))
}
