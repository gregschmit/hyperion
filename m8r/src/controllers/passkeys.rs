use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

use axum::{
    http::{HeaderMap, StatusCode},
    Extension,
};
use loco_rs::{controller::ErrorDetail, hash, prelude::*};
use serde::{Deserialize, Serialize};
use serde_json::json;
use webauthn_rs::{
    prelude::{PublicKeyCredential, RegisterPublicKeyCredential},
    DEFAULT_AUTHENTICATOR_TIMEOUT,
};

use crate::{
    initializers::access::{self, Caller, USER},
    models::passkeys::{Challenge, Model, INVALID},
    views,
};

const COOKIE: &str = "m8r_passkey";
const LIMIT: usize = 64;

// Loco replaces Unauthorized descriptions with a generic permission error.
fn refused(message: &'static str) -> Error {
    Error::CustomError(
        StatusCode::UNAUTHORIZED,
        ErrorDetail::new("unauthorized", message),
    )
}

struct Pending {
    id: String,
    started: Instant,
    challenge: Challenge,
}

/// Public sign-in requests must not crowd out enrollment.
#[derive(Clone, Default)]
pub(crate) struct Challenges {
    login: Prompts,
    registration: Prompts,
}

/// The browser gets a signed handle. Only the web process holds the single-use state.
#[derive(Clone, Default)]
struct Prompts(Arc<Mutex<Vec<Pending>>>);

impl Prompts {
    fn start(
        &self,
        cookies: SignedCookies,
        (options, challenge): (impl Serialize, Challenge),
    ) -> Result<Response> {
        let id = hash::random_string(32);
        let cookie = cookies
            .options()
            .clone()
            .with_max_age(Some(DEFAULT_AUTHENTICATOR_TIMEOUT.as_secs()))
            .cookie(COOKIE, id.clone());
        let mut pending = self.0.lock().map_err(|_| Error::InternalServerError)?;
        pending.retain(|p| p.started.elapsed() < DEFAULT_AUTHENTICATOR_TIMEOUT);
        if pending.len() >= LIMIT {
            return Ok((
                StatusCode::TOO_MANY_REQUESTS,
                Json(
                    json!({"description": "Too many passkey prompts. Try again in a few minutes."}),
                ),
            )
                .into_response());
        }
        pending.push(Pending {
            id,
            started: Instant::now(),
            challenge,
        });
        Ok((cookies.add(cookie), Json(options)).into_response())
    }

    fn take(&self, cookies: &SignedCookies) -> Result<Challenge> {
        let mut pending = self.0.lock().map_err(|_| Error::InternalServerError)?;
        let current = cookies
            .get(COOKIE)
            .and_then(|id| pending.iter().position(|p| p.id == id.value()))
            .map(|index| pending.swap_remove(index))
            .filter(|p| p.started.elapsed() < DEFAULT_AUTHENTICATOR_TIMEOUT);
        match current {
            Some(p) => Ok(p.challenge),
            None => Err(refused("That prompt expired. Try again.")),
        }
    }
}

#[debug_handler]
async fn index(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
) -> Result<Response> {
    let keys = Model::list(&ctx.db).await?;
    let passkeys = keys.iter().map(|key| json!({
        "id": key.id,
        "name": key.name,
        "added": views::time(&key.created_at),
        "last_used": key.last_used_at.as_ref().map(views::time).unwrap_or_else(|| "Never".into()),
    })).collect::<Vec<_>>();
    views::settings_page(
        &v,
        &ctx,
        &caller,
        "passkeys/index.html",
        "/passkeys",
        json!({ "passkeys": passkeys }),
    )
    .await
}

#[derive(Deserialize)]
struct Registration {
    name: String,
}

#[debug_handler]
async fn register(
    State(ctx): State<AppContext>,
    SharedStore(pending): SharedStore<Challenges>,
    cookies: SignedCookies,
    Json(form): Json<Registration>,
) -> Result<Response> {
    pending
        .registration
        .start(cookies, Challenge::register(&ctx, &form.name).await?)
}

#[debug_handler]
async fn enroll(
    State(ctx): State<AppContext>,
    SharedStore(pending): SharedStore<Challenges>,
    cookies: SignedCookies,
    Json(response): Json<RegisterPublicKeyCredential>,
) -> Result<Response> {
    pending
        .registration
        .take(&cookies)?
        .enroll(&ctx, response)
        .await?;
    Ok((cookies.remove(COOKIE), format::empty_json()?).into_response())
}

#[debug_handler]
async fn login(
    State(ctx): State<AppContext>,
    SharedStore(pending): SharedStore<Challenges>,
    cookies: SignedCookies,
) -> Result<Response> {
    pending.login.start(cookies, Challenge::login(&ctx).await?)
}

#[debug_handler]
async fn verify(
    State(ctx): State<AppContext>,
    SharedStore(pending): SharedStore<Challenges>,
    cookies: SignedCookies,
    session: Session,
    Json(response): Json<PublicKeyCredential>,
) -> Result<Response> {
    let challenge = pending.login.take(&cookies)?;
    challenge
        .verify(&ctx, response)
        .await
        .map_err(|err| match err {
            Error::Unauthorized(_) => refused(INVALID),
            other => other,
        })?;
    let session = session
        .renew()
        .set_user_id(USER)
        .map_jar(|jar| jar.remove(COOKIE));
    Ok((session, format::empty_json()?).into_response())
}

#[debug_handler]
async fn remove(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    Model::remove(&ctx.db, id).await?;
    format::redirect("/passkeys")
}

#[debug_handler]
async fn sign_out(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    session: Session,
) -> Result<Response> {
    // A terminal's WebSocket ends with the session.
    access::signed_out(&ctx, &headers);
    let session = session.clear().map_jar(|jar| jar.remove(COOKIE));
    Ok((session, format::redirect("/")?).into_response())
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/passkeys")
        .add("/", get(index))
        .add("/register/start", post(register))
        .add("/register/finish", post(enroll))
        .add("/login/start", post(login))
        .add("/login/finish", post(verify))
        .add("/{id}/remove", post(remove))
        .add("/sign-out", post(sign_out))
}
