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
    initializers::access::{self, Caller},
    models::{
        passkeys::{Challenge, Model, INVALID},
        sessions, sign_in_codes, Checked,
    },
    settings::Settings,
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
            // Anyone can start a prompt. So a full list takes the new one and ends its
            // oldest: a flood of them keeps nobody's sign-in out.
            let oldest = (0..pending.len()).min_by_key(|index| pending[*index].started);
            if let Some(oldest) = oldest {
                pending.swap_remove(oldest);
            }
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
    Extension(session): Extension<sessions::Model>,
) -> Result<Response> {
    page(&v, &ctx, &caller, &session, None).await
}

/// The Passkeys page, for the browser of `session`: the passkeys, the sessions, and how a
/// device with no passkey gets in. `made`: a sign-in code that was asked for just now, to
/// show this one time, or why there's none.
pub(crate) async fn page(
    v: &TeraView,
    ctx: &AppContext,
    caller: &Caller,
    session: &sessions::Model,
    made: Option<Checked<String>>,
) -> Result<Response> {
    let keys = Model::list(&ctx.db).await?;
    let passkeys = keys.iter().map(|key| json!({
        "id": key.id,
        "name": key.name,
        "created_at": views::time(&key.created_at),
        "last_used_at": key.last_used_at.as_ref().map_or_else(|| "Never".into(), views::time),
    })).collect::<Vec<_>>();
    let live = sessions::Model::list(&ctx.db).await?;
    let sessions = live
        .iter()
        .map(|(row, passkey)| {
            json!({
                "id": row.id,
                "passkey": passkey.as_ref().map(|passkey| &passkey.name),
                "by_code": row.by_code,
                "created_at": views::time(&row.created_at),
                "last_used_at": views::time(&row.last_used_at),
                "expires_at": views::time(&row.expires_at),
                "current": row.id == session.id,
            })
        })
        .collect::<Vec<_>>();
    let (code, problem) = match made {
        Some(Ok(code)) => (Some(code), None),
        Some(Err(problem)) => (None, Some(problem)),
        None => (None, None),
    };
    let data = json!({
        "passkeys": passkeys,
        "sessions": sessions,
        // A sign-in code is there to add a passkey. The page says so until the session has
        // one.
        "add_passkey_now": session.passkey_id.is_none(),
        "expires_at": views::time(&session.expires_at),
        "code": code,
        "problem": problem,
        // A code of the command line shows nowhere else.
        "live_codes": sign_in_codes::Model::live(&ctx.db).await?,
        "url": Settings::from_context(ctx)?.url,
        "code_minutes": sign_in_codes::LIFETIME.num_minutes(),
        "idle_days": sessions::IDLE.num_days(),
        "lifetime_days": sessions::LIFETIME.num_days(),
        "code_lifetime_hours": sessions::CODE_LIFETIME.num_hours(),
    });
    views::settings_page(v, ctx, caller, "passkeys/index.html", "/passkeys", data).await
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

/// Keep the passkey that a device made. A session that a sign-in code started is that
/// passkey's from now on: whoever removes the passkey of a lost device ends this session
/// too.
#[debug_handler]
async fn enroll(
    State(ctx): State<AppContext>,
    SharedStore(pending): SharedStore<Challenges>,
    cookies: SignedCookies,
    Extension(caller): Extension<Caller>,
    Extension(session): Extension<sessions::Model>,
    remote: RemoteIP,
    Json(response): Json<RegisterPublicKeyCredential>,
) -> Result<Response> {
    let passkey_id = pending
        .registration
        .take(&cookies)?
        .enroll(&ctx, response)
        .await?;
    let from = access::address(remote);
    let by = caller.who(Some(&session));
    tracing::info!(%from, by, passkey_id, "A passkey was added");
    session.adopt(&ctx.db, passkey_id).await?;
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
    headers: HeaderMap,
    remote: RemoteIP,
    Json(response): Json<PublicKeyCredential>,
) -> Result<Response> {
    let challenge = pending.login.take(&cookies)?;
    let passkey_id = challenge
        .verify(&ctx, response)
        .await
        .map_err(|err| match err {
            Error::Unauthorized(_) => refused(INVALID),
            other => other,
        })?;
    let started = match sessions::Model::start(&ctx.db, Some(passkey_id)).await {
        Ok(started) => started,
        // Someone removed the passkey a moment ago.
        Err(ModelError::EntityNotFound) => return Err(refused(INVALID)),
        Err(err) => return Err(err.into()),
    };
    let from = access::address(remote);
    let session_id = started.1.id;
    tracing::info!(%from, session_id, passkey_id, "A passkey signed in");
    let session = access::session_started(&ctx, &headers, started).await?;
    let session = session.map_jar(|jar| jar.remove(COOKIE));
    Ok((session, format::empty_json()?).into_response())
}

/// Remove a passkey. Its sessions end with it: their rows go with its row.
#[debug_handler]
async fn remove(
    State(ctx): State<AppContext>,
    Path(id): Path<i64>,
    Extension(caller): Extension<Caller>,
    Extension(session): Extension<sessions::Model>,
    remote: RemoteIP,
) -> Result<Response> {
    Model::remove(&ctx.db, id).await?;
    let from = access::address(remote);
    let by = caller.who(Some(&session));
    tracing::info!(%from, by, passkey_id = id, "A passkey was removed, and its sessions ended");
    access::session_ended(&ctx);
    format::redirect("/passkeys")
}

/// End the session of this browser.
#[debug_handler]
async fn sign_out(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Extension(session): Extension<sessions::Model>,
    remote: RemoteIP,
) -> Result<Response> {
    let from = access::address(remote);
    let session_id = session.id;
    let session = access::end_session(&ctx, &headers).await?;
    tracing::info!(%from, session_id, "A session ended: it signed out");
    let session = session.map_jar(|jar| jar.remove(COOKIE));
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
