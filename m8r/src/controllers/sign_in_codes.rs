//! The sign-in codes: how a device with no passkey gets in. A signed-in browser makes one
//! on the Passkeys page, for another device, and so does `m8r-cli task code`. The sign-in
//! page sends one here.

#![allow(clippy::missing_errors_doc)]

use axum::{
    http::{HeaderMap, StatusCode},
    Extension,
};
use loco_rs::prelude::*;
use serde::Deserialize;

use super::passkeys;
use crate::{
    initializers::access::{self, Caller},
    models::{
        sessions,
        sign_in_codes::{Model, Tries},
    },
};

/// What a code that m8r doesn't take is told. It doesn't say what's wrong with the code.
const REFUSED: &str = "That sign-in code is wrong, or it was used, or its time is over. Make \
                       a new one, and try again.";

const TOO_MANY: &str = "Too many wrong sign-in codes came in the last minutes, so m8r checks \
                        none for now. Your code isn't spent. Wait a few minutes and try again, \
                        with a new code if this one's time is over.";

/// What a session that has no passkey is told when it asks for a code.
const NO_PASSKEY: &str = "Add a passkey first. A session that a sign-in code started makes no \
                          sign-in code until it has a passkey.";

/// What a session that ended a moment ago is told, as the guard tells it.
const NO_SESSION: &str = "Sign in to continue.";

/// Make a code for another device. The Passkeys page shows it, this one time. The code is
/// this session's, and ends with it. A session that a sign-in code started makes none here
/// until it has a passkey: the page's codes make no chain of 8-hour sessions with no
/// passkey on the list. That's the page's rule and no wall: a session opens a terminal,
/// and `task code` runs there.
#[debug_handler]
pub async fn create(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Extension(session): Extension<sessions::Model>,
    remote: RemoteIP,
) -> Result<Response> {
    if session.passkey_id.is_none() {
        let made = Some(Err(NO_PASSKEY.to_string()));
        return passkeys::page(&v, &ctx, &caller, &session, made).await;
    }
    let secret = &ctx.config.get_jwt_config()?.secret;
    let made = match Model::create(&ctx.db, secret, Some(&session)).await {
        // The session ended while this request was on its way.
        Err(ModelError::EntityNotFound) => {
            return Ok(access::sign_in_page(StatusCode::UNAUTHORIZED, NO_SESSION));
        }
        made => made?,
    };
    let from = access::address(remote);
    let by = caller.who(Some(&session));
    tracing::info!(%from, by, "A sign-in code was made");
    passkeys::page(&v, &ctx, &caller, &session, Some(Ok(made))).await
}

#[derive(Deserialize)]
pub struct Typed {
    code: String,
}

/// Sign in with the code that the sign-in page's form sends. A right code is spent, and its
/// session is for adding a passkey, so the browser goes to the Passkeys page. A code that
/// isn't right counts as a wrong try (see `Tries`), and the log gets no code: a line for
/// each try, with the address that it came from.
#[debug_handler]
pub async fn spend(
    State(ctx): State<AppContext>,
    SharedStore(tries): SharedStore<Tries>,
    remote: RemoteIP,
    headers: HeaderMap,
    Form(typed): Form<Typed>,
) -> Result<Response> {
    let from = access::address(remote);
    let address = match remote {
        RemoteIP::Forwarded(address) | RemoteIP::Socket(address) => Some(address),
        RemoteIP::None => None,
    };
    let Some(counted) = tries.start(address) else {
        tracing::warn!(%from, "A sign-in code was refused: too many wrong ones came");
        return Ok(access::sign_in_page(
            StatusCode::TOO_MANY_REQUESTS,
            TOO_MANY,
        ));
    };
    let secret = &ctx.config.get_jwt_config()?.secret;
    let Some(used) = Model::sign_in(&ctx.db, secret, &typed.code).await? else {
        tracing::warn!(%from, "A sign-in code was refused");
        return Ok(access::sign_in_page(StatusCode::UNAUTHORIZED, REFUSED));
    };
    counted.right();
    // The command has no line for a code that it makes: what it prints goes to whoever
    // runs it, and not to this log. So this line says who made the code.
    let made_by = match used.session_id {
        Some(id) => format!("session {id}"),
        None => "the command".to_string(),
    };
    let session_id = used.started.1.id;
    tracing::info!(%from, session_id, made_by, "A sign-in code signed in");
    let session = access::session_started(&ctx, &headers, used.started).await?;
    Ok((session, format::redirect("/passkeys")?).into_response())
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/sign_in_codes")
        .add("/", post(create))
        .add("/use", post(spend))
}
