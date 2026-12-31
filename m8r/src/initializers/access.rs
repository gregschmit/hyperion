//! One guard decides for every page, API path and static file. Without a session, a token or
//! a share link, a request gets only what the end of this comment lists.
//!
//! Who asks is one of four:
//!
//! - The holder of a session, who covers everything. A passkey starts a session, and so does
//!   a sign-in code, for a device that has no passkey yet. A session is a row of `sessions`.
//!   Its cookie (Loco's signed cookie) carries the id that finds the row, and proves nothing
//!   by itself: the guard takes it only while the row is live (see `sessions::Model::of`).
//!   So a session that someone ended opens nothing, whoever has a copy of its cookie.
//! - The holder of a token, in an `Authorization: Bearer` header, who covers the token's
//!   scope. A token is one that `task token` made, or a run's own, which works while the run
//!   does.
//! - The holder of a connection's access token, in the same header, who covers the
//!   connection's scope at the MCP endpoint and gets nothing anywhere else. The owner approved
//!   the connection for an OAuth client, and can revoke it (see `controllers::oauth`).
//! - The holder of a run's share link, who reads that run until the link's token says, and
//!   nothing else.
//!
//! What they can use is the same for a page and for the API. A path is part of a resource:
//! `/agent_tasks` and `/api/agent_tasks` are both `agent_tasks`. A scope names the resources that it covers.
//!
//! A browser sends a session's cookie with every request to m8r, whichever site's page makes
//! the request. So on a session, a request that changes something must come from one of
//! m8r's own pages. So must one that asks for a WebSocket: it's a GET, and what then goes
//! over it changes things. A token is in a header, which no other site can make a browser
//! send. `from_m8r` has the rule: one rule for the changes, the WebSockets and the requests
//! that sign someone in.
//!
//! The MCP endpoint (`/mcp`) takes a token and nothing else: its clients aren't browsers. Its
//! tools look at the token's scope themselves. When it refuses, it says where an OAuth client
//! learns how to get a token.
//!
//! What's public, and why:
//!
//! - `POST /passkeys/login/start` and `/finish`: sign-in starts with no session.
//! - `POST /sign_in_codes/use`: the sign-in page's form sends a sign-in code there, from a
//!   device that has no passkey and so no session. The code is its proof, and m8r checks
//!   few wrong ones (see `sign_in_codes::Tries`). Like the passkey's two, it must come from
//!   m8r's own page. Another site's page gains nothing by it anyway: it would have to know a
//!   code, and whoever knows one signs in without the owner's browser. No address takes a
//!   code in its query, so none gets into a log or is spent by what only fetches a link.
//! - `GET /.well-known/oauth-protected-resource`, the same with `/mcp` after it, and
//!   `GET /.well-known/oauth-authorization-server`: an OAuth client reads there where and how
//!   to sign in, before it has a token.
//! - `POST /oauth/token`: a client exchanges a code or a refresh token for tokens. What it
//!   sends is its proof.
//! - `GET /static/brand/<file>`: one of the brand's files, which are the icons, the logo and
//!   the web manifest in `assets/static/brand`. A browser asks for a page's icons and manifest
//!   with no session, a phone needs them to put m8r on its home screen, and the sign-in page
//!   shows the logo. Whatever is in that folder is public. So nothing goes there but the
//!   brand's own pictures and manifest, and a test lists what it holds.
//! - `GET /favicon.ico`: a browser asks for it by itself when a page names no icon. The
//!   answer is the address of the brand's icon, in that folder.
//!
//! Each is one path, or one plain file name in the brand's folder, for a read (`GET` or
//! `HEAD`) or for that one `POST`, and nothing beside it is public. The consent page
//! (`/oauth/authorize`) takes a session and nothing else: a token can't approve a
//! connection. Neither can a token say who gets in: only a session manages the passkeys,
//! the sessions and the sign-in codes (see `OWN`).
//!
//! The log gets a line at `info` for each thing that changes who gets in, or that uses the
//! most that a caller can have: a sign-in, a session's end, a passkey, a sign-in code, a
//! connection, a terminal, a save of the settings. Each is a sentence with the caller's
//! address (`from`, see `address`), who did it (`by`, see `Caller::who`) and the ids of the
//! rows. No line has a code, a token, a cookie or a key.

use std::time::Duration;

use async_trait::async_trait;
use axum::{
    extract::{OriginalUri, Request, State},
    http::{header, request::Parts, HeaderMap, HeaderValue, Method, StatusCode, Uri},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    Json, Router as AxumRouter,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use loco_rs::prelude::{RemoteIP, Session};
use loco_rs::{
    app::{AppContext, Initializer},
    auth::{
        cookies::{self, CookieOptions, SignedCookies},
        jwt::JWT,
    },
    hash, Error, Result,
};
use serde_json::{json, Map, Value};
use sha2::Sha256;
use tokio::{
    sync::watch,
    time::{interval_at, Instant},
};
use url::Url;

use crate::{
    controllers::{oauth, passkeys},
    models::{agent_session_turns, agent_task_runs, connections, sessions, sign_in_codes, tokens},
    settings::Settings,
    views,
};

/// The query parameter that carries a share link's token.
const TOKEN: &str = "token";

/// What a session's cookie holds: the id of its row (see `sessions`).
const ID: &str = "id";

/// Where the sign-in page sends a sign-in code.
const USE_CODE: &str = "/sign_in_codes/use";

/// The resources that say who gets in. Only a session manages them: no token does,
/// whatever it covers.
const OWN: [&str; 3] = ["passkeys", "sessions", "sign_in_codes"];

/// How much of an HMAC-SHA256 a link's token carries. Half of it is plenty to keep anyone
/// without the secret from making one, and it keeps a link short.
const SEAL: usize = 16;

/// How long a run's share link works.
pub const SHARE_LIMIT: Duration = Duration::from_secs(72 * 60 * 60);

/// What the holder of a session is called, where a token's holder is called by the token's
/// name.
const SESSION: &str = "session";

/// A run can keep the git items, and so can a session's turn. The guard also lets them
/// publish artifacts.
const RUN_SCOPE: &str = "git_items";

/// Where the brand's files are served, from `assets/static/brand`. They're for anyone.
const BRAND: &str = "/static/brand/";

/// Who makes a request. The guard puts it in the request, for what answers.
/// Keep this out of debug logs because a guest carries the share token.
#[derive(Clone)]
pub enum Caller {
    /// Someone who covers a scope (see `tokens::covers`): the holder of a session, called
    /// `session`, or of a token, called by the token's name, or `run <id>` for a run's own
    /// and `turn <id>` for the one of a turn of an agent's session.
    Holder {
        name: String,
        scope: String,
        /// Only a verified run token carries this, regardless of a token's name.
        run_id: Option<i64>,
        /// Whether a run's agent or a turn's asks: only a verified token of one says so.
        agent: bool,
    },
    /// A guest can read one run. Its HTML artifacts use the same token and expiry.
    Guest { run_id: i64, token: String },
}

impl Caller {
    #[must_use]
    pub fn covers(&self, resource: &str) -> bool {
        match self {
            Self::Holder { scope, .. } => tokens::covers(scope, resource),
            Self::Guest { .. } => false,
        }
    }

    #[must_use]
    pub fn is_guest(&self) -> bool {
        matches!(self, Self::Guest { .. })
    }

    /// Who this is, for a line of the log: `session 3`, or a token by its name. `session`
    /// is the caller's own, if a session got it in. Nothing of this opens anything.
    #[must_use]
    pub fn who(&self, session: Option<&sessions::Model>) -> String {
        match (session, self) {
            (Some(session), _) => format!("session {}", session.id),
            (None, Self::Holder { name, .. }) => format!("token {name:?}"),
            (None, Self::Guest { run_id, .. }) => format!("share link of run {run_id}"),
        }
    }
}

/// A caller's address, for a line of the log: the address alone, whether the proxy gave it
/// or the connection did. `unknown`, when the request has none.
#[must_use]
pub fn address(remote: RemoteIP) -> String {
    match remote {
        RemoteIP::Forwarded(address) | RemoteIP::Socket(address) => address.to_string(),
        RemoteIP::None => "unknown".to_string(),
    }
}

pub struct AccessInitializer;

#[async_trait]
impl Initializer for AccessInitializer {
    fn name(&self) -> String {
        "access".to_string()
    }

    async fn after_routes(&self, router: AxumRouter, ctx: &AppContext) -> Result<AxumRouter> {
        ctx.shared_store.insert(passkeys::Challenges::default());
        ctx.shared_store.insert(sign_in_codes::Tries::default());
        ctx.shared_store.insert(Endings::default());
        Ok(router.layer(middleware::from_fn_with_state(ctx.clone(), guard)))
    }
}

/// Counts the sessions that ended in this process, for what a session leaves open, as a
/// WebSocket (see `until_refused`).
#[derive(Clone, Default)]
struct Endings(watch::Sender<u64>);

/// What a share link's token says: when the link stops working, in seconds since 1970. The
/// run that it opens is in the link's address, and the seal covers both, so a token fits no
/// other run.
#[derive(Debug, PartialEq, Eq)]
struct Share {
    expires: u32,
}

impl Share {
    /// The bytes that say when.
    const FACTS: usize = 4;

    /// The token for run `run_id`: 20 bytes, so 27 characters.
    fn token(&self, secret: &str, run_id: i64) -> Option<String> {
        let mut bytes = self.expires.to_be_bytes().to_vec();
        let seal = self.seal(secret, run_id)?.finalize().into_bytes();
        bytes.extend(&seal[..SEAL]);
        Some(URL_SAFE_NO_PAD.encode(bytes))
    }

    /// Read a token that m8r made with this secret for run `run_id`. Any other text is none.
    fn read(secret: &str, run_id: i64, token: &str) -> Option<Self> {
        let bytes = URL_SAFE_NO_PAD.decode(token).ok()?;
        if bytes.len() != Self::FACTS + SEAL {
            return None;
        }
        let (expires, seal) = bytes.split_at(Self::FACTS);
        let share = Self {
            expires: u32::from_be_bytes(expires.try_into().ok()?),
        };
        // In constant time: the answer mustn't say how much of a guess was right.
        share
            .seal(secret, run_id)?
            .verify_truncated_left(seal)
            .ok()?;
        Some(share)
    }

    /// Whether the link still works.
    fn works(&self) -> bool {
        Utc::now().timestamp() <= i64::from(self.expires)
    }

    /// The HMAC of the run and the time under m8r's secret. Its first words keep it apart
    /// from anything else that the secret signs.
    fn seal(&self, secret: &str, run_id: i64) -> Option<Hmac<Sha256>> {
        let mut seal = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).ok()?;
        seal.update(b"m8r share link\n");
        seal.update(&run_id.to_be_bytes());
        seal.update(&self.expires.to_be_bytes());
        Some(seal)
    }
}

/// The time `seconds` from now, as a link's token holds it.
fn expiry(seconds: u64) -> u32 {
    let now = u64::try_from(Utc::now().timestamp()).unwrap_or_default();
    u32::try_from(now.saturating_add(seconds)).unwrap_or(u32::MAX)
}

/// Make a share link for run `run_id`, and say when it stops working. For `seconds`, it opens
/// that run with no session, to read, and nothing else.
///
/// # Errors
/// When the JWT settings, which hold m8r's secret, are missing.
pub fn share_link(ctx: &AppContext, run_id: i64, seconds: u64) -> Result<(String, DateTime<Utc>)> {
    let share = Share {
        expires: expiry(seconds),
    };
    let token = share
        .token(&ctx.config.get_jwt_config()?.secret, run_id)
        .ok_or_else(|| Error::string("m8r couldn't sign the link"))?;
    let until = DateTime::<Utc>::from_timestamp(share.expires.into(), 0).unwrap_or_default();
    let url = Settings::from_context(ctx)?.url;
    let link = format!(
        "{}/agent_task_runs/{run_id}?{TOKEN}={token}",
        url.trim_end_matches('/')
    );
    Ok((link, until))
}

/// A request that has these headers and no more, for the guard to look at again.
fn sent(headers: &HeaderMap) -> Parts {
    let (mut parts, ()) = axum::http::Request::new(()).into_parts();
    parts.headers = headers.clone();
    parts
}

/// Whether whoever sent these headers covers `resource` now, as the guard decides it: by a
/// session's cookie, or by a token. For what stays open long after its request, as a
/// WebSocket does: a session ends, and a token can be revoked (see `until_refused`). The
/// question is no use of the session.
pub async fn covers_now(ctx: &AppContext, headers: &HeaderMap, resource: &str) -> bool {
    match entry(ctx, &sent(headers), true).await {
        Ok(Entry { caller, .. }) => caller.covers(resource),
        Err(_) => false,
    }
}

/// The same, for something that the caller does now over what stays open: a person types
/// in a terminal. On a session, that's a use of it, as a request is.
pub async fn uses_now(ctx: &AppContext, headers: &HeaderMap, resource: &str) -> bool {
    match entry(ctx, &sent(headers), true).await {
        Ok(Entry { caller, session }) if caller.covers(resource) => {
            used(ctx, session.as_ref()).await;
            true
        }
        Ok(_) | Err(_) => false,
    }
}

/// Write down that a session was used, if this is one. A use that can't be written is no
/// reason to turn its request away: the session then ends a little sooner.
async fn used(ctx: &AppContext, session: Option<&sessions::Model>) {
    let Some(session) = session else {
        return;
    };
    if let Err(err) = session.used(&ctx.db).await {
        tracing::warn!(reason = %err, "m8r couldn't write down that a session was used");
    }
}

/// The session whose id the cookie of these headers carries, if the cookie's signature
/// holds and its row is live.
async fn session_of(
    ctx: &AppContext,
    session: &Session,
) -> std::result::Result<Option<sessions::Model>, Refusal> {
    let Some(id) = session.get::<String>(ID) else {
        return Ok(None);
    };
    sessions::Model::of(&ctx.db, &id)
        .await
        .map_err(|_| Refusal::failed("m8r couldn't check your session."))
}

/// Give the browser that sent these headers a session that started just now: `started` is
/// the id for its cookie, and its row. The cookie lives as long as the row can, and the row
/// decides. The session that the browser had ends: a sign-in never goes on with an id from
/// before it.
///
/// # Errors
/// When a query fails, or the cookie's key is missing.
pub async fn session_started(
    ctx: &AppContext,
    headers: &HeaderMap,
    (id, row): (String, sessions::Model),
) -> Result<Session> {
    let key = cookies::key(ctx)?;
    let options = CookieOptions::from_config(&ctx.config);
    let had = SignedCookies::from_headers(headers, key.clone(), options.clone());
    let had = Session::from_jar(had, Session::cookie_name(ctx)).get::<String>(ID);
    if let Some(id) = had {
        sessions::Model::end_of(&ctx.db, &id).await?;
        session_ended(ctx);
    }
    let lasts = (row.expires_at.with_timezone(&Utc) - Utc::now()).num_seconds();
    let options = options.with_max_age(Some(u64::try_from(lasts).unwrap_or_default()));
    let jar = SignedCookies::from_headers(headers, key, options);
    Session::from_jar(jar, Session::cookie_name(ctx))
        .renew()
        .insert(ID, &id)
}

/// End the session of the browser that sent these headers, and give the session that
/// takes its cookie away.
///
/// # Errors
/// When a query fails, or the cookie's key is missing.
pub async fn end_session(ctx: &AppContext, headers: &HeaderMap) -> Result<Session> {
    let jar = SignedCookies::from_headers(
        headers,
        cookies::key(ctx)?,
        CookieOptions::from_config(&ctx.config),
    );
    let session = Session::from_jar(jar, Session::cookie_name(ctx));
    if let Some(id) = session.get::<String>(ID) {
        sessions::Model::end_of(&ctx.db, &id).await?;
        session_ended(ctx);
    }
    Ok(session.clear())
}

/// Tell what the sessions left open that a session ended: each then asks the guard again
/// at once (see `until_refused`). Call it after a session's row goes.
pub fn session_ended(ctx: &AppContext) {
    if let Some(endings) = ctx.shared_store.get::<Endings>() {
        endings.0.send_modify(|count| *count += 1);
    }
}

/// Wait until whoever sent these headers no longer covers `resource`, as `covers_now` says.
/// For what a request leaves open, as a WebSocket or a stream of events, which then ends
/// too. It asks at once, then whenever a session ends, and every `every` by itself: a
/// session's time comes, and a token is revoked, and nothing tells of those.
pub async fn until_refused(ctx: &AppContext, headers: &HeaderMap, resource: &str, every: Duration) {
    let mut ending = Ending::of(ctx);
    let mut again = interval_at(Instant::now() + every, every);
    while covers_now(ctx, headers, resource).await {
        tokio::select! {
            _ = again.tick() => {}
            () = ending.wait() => {}
        }
    }
}

/// Waits until a session ends. The rows say whether it was the session of what waits, so
/// that then asks `covers_now`. Only a session that this process ended is told here.
struct Ending(Option<watch::Receiver<u64>>);

impl Ending {
    fn of(ctx: &AppContext) -> Self {
        let endings = ctx.shared_store.get::<Endings>();
        Self(endings.map(|endings| endings.0.subscribe()))
    }

    /// Wait until the next session ends.
    async fn wait(&mut self) {
        let told = match &mut self.0 {
            Some(endings) => endings.changed().await.is_ok(),
            None => false,
        };
        if !told {
            // Nothing tells, or what told is gone, and so are the pages.
            std::future::pending::<()>().await;
        }
    }
}

/// The sign-in page, with `why` it shows: for a code that m8r refuses.
#[must_use]
pub fn sign_in_page(status: StatusCode, why: &str) -> Response {
    Refusal {
        status,
        ..Refusal::no_session(why)
    }
    .answer(false)
}

/// Make the token that lets run `run_id` use the API. It works while the run is running, and
/// for `seconds` at most.
///
/// # Errors
/// When the JWT settings are missing, or the secret isn't base64.
pub fn run_token(ctx: &AppContext, run_id: i64, seconds: u64) -> Result<String> {
    agent_token(ctx, "run", run_id, seconds)
}

/// Make the token that lets the agent of turn `turn_id` of a session use the API. It works
/// while the agent answers, and for `seconds` at most.
///
/// # Errors
/// When the JWT settings are missing, or the secret isn't base64.
pub fn turn_token(ctx: &AppContext, turn_id: i64, seconds: u64) -> Result<String> {
    agent_token(ctx, "turn", turn_id, seconds)
}

/// A token for an agent that m8r started: `what` it's for, a run or a turn, and which one.
fn agent_token(ctx: &AppContext, what: &str, id: i64, seconds: u64) -> Result<String> {
    let mut claims = Map::new();
    claims.insert("use".to_string(), json!(what));
    claims.insert(what.to_string(), json!(id));
    JWT::new(&ctx.config.get_jwt_config()?.secret)
        .generate_token(seconds, hash::random_string(20), claims)
        .map_err(|err| Error::string(&err.to_string()))
}

/// How a request got in: who makes it, and by which session, if a session's cookie says
/// who. A browser sends that by itself.
struct Entry {
    caller: Caller,
    session: Option<sessions::Model>,
}

/// Why a request gets nothing.
struct Refusal {
    status: StatusCode,
    why: String,
    /// What to do about it, as HTML. Only a page says it.
    how: &'static str,
}

impl Refusal {
    fn new(status: StatusCode, why: impl Into<String>) -> Self {
        Self {
            status,
            why: why.into(),
            how: "",
        }
    }

    /// For someone that m8r doesn't know.
    fn unknown(why: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, why)
    }

    /// For someone with no session: how to get one.
    fn no_session(why: impl Into<String>) -> Self {
        Self {
            how: concat!(
                include_str!("../../assets/views/passkeys/login.html"),
                "<script>",
                include_str!("../../assets/static/passkeys.js"),
                "</script>"
            ),
            ..Self::unknown(why)
        }
    }

    fn failed(why: &str) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, why)
    }

    fn failed_token<E>(_: E) -> Self {
        Self::failed("m8r couldn't check the token.")
    }

    /// The answer: JSON in the shape of Loco's errors, or a page that stands alone, since the
    /// stylesheet needs a session too.
    fn answer(self, json: bool) -> Response {
        let Self { status, why, how } = self;
        if !json {
            // The reason can hold a token's name, which is someone's own words.
            let why = why
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            let page = views::alone(&format!("<p>{why}</p>{how}"));
            let headers = [
                (header::REFERRER_POLICY, "no-referrer"),
                (header::CONTENT_SECURITY_POLICY, "frame-ancestors 'none'"),
            ];
            return no_store((status, headers, Html(page))).into_response();
        }
        let error = match status {
            StatusCode::UNAUTHORIZED => "unauthorized",
            StatusCode::FORBIDDEN => "forbidden",
            StatusCode::TOO_MANY_REQUESTS => "too_many_requests",
            _ => "internal_server_error",
        };
        let body = Json(json!({ "error": error, "description": why }));
        if status == StatusCode::UNAUTHORIZED {
            return (status, [(header::WWW_AUTHENTICATE, "Bearer")], body).into_response();
        }
        (status, body).into_response()
    }

    /// The MCP endpoint's answer. To someone that m8r doesn't know, it also says where an
    /// OAuth client reads how to sign in (RFC 9728), and which scopes it can ask for.
    /// `with_token`: the request had a token, which is the thing that's wrong (RFC 6750).
    fn challenge(self, ctx: &AppContext, with_token: bool) -> Response {
        let unknown = self.status == StatusCode::UNAUTHORIZED;
        let mut answer = self.answer(true);
        let Ok(at) = oauth::Addresses::from_context(ctx) else {
            return answer;
        };
        if !unknown {
            return answer;
        }
        let mut challenge = format!(
            "Bearer resource_metadata=\"{}\", scope=\"{}\"",
            at.resource_metadata(),
            connections::offered(None).join(" ")
        );
        if with_token {
            challenge.push_str(", error=\"invalid_token\"");
        }
        if let Ok(challenge) = HeaderValue::from_str(&challenge) {
            answer
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, challenge);
        }
        answer
    }
}

/// Whether anyone can make this request, with no session and no token. The head of this file
/// says why for each.
fn public(method: &Method, path: &str) -> bool {
    match path {
        "/passkeys/login/start" | "/passkeys/login/finish" | USE_CODE | "/oauth/token" => {
            method == Method::POST
        }
        "/.well-known/oauth-protected-resource"
        | "/.well-known/oauth-protected-resource/mcp"
        | "/.well-known/oauth-authorization-server" => [Method::GET, Method::HEAD].contains(method),
        _ => false,
    }
}

async fn guard(State(ctx): State<AppContext>, request: Request, next: Next) -> Response {
    let (mut parts, body) = request.into_parts();
    let path = parts.uri.path().to_string();
    // Anyone may look at the brand's files, whoever they are.
    if [Method::GET, Method::HEAD].contains(&parts.method) {
        if path == "/favicon.ico" {
            return Redirect::temporary(&format!("{BRAND}favicon.ico")).into_response();
        }
        if brand_file(&path) {
            return next.run(Request::from_parts(parts, body)).await;
        }
    }
    let mcp = path == "/mcp" || path.starts_with("/mcp/");
    let own = resource(&path).is_some_and(|resource| OWN.contains(&resource));
    let oauth = path.starts_with("/oauth/");
    let connections = path == "/connections" || path.starts_with("/connections/");
    let public = public(&parts.method, &path);
    // The requests that sign someone in: the passkey's two, and the sign-in code's.
    let login = public && own;
    let json = (login && path != USE_CODE)
        || path.starts_with("/passkeys/register/")
        || mcp
        || path == "/api"
        || path.starts_with("/api/");

    // Even an all-scope API token can't say who gets in, or approve a connection.
    if own && bearer(&parts).is_some() {
        let why = "Use a browser session for passkeys, sessions and sign-in codes.";
        return Refusal::new(StatusCode::FORBIDDEN, why).answer(json);
    }
    if oauth && !public && bearer(&parts).is_some() {
        let why = "Use a browser session to approve a connection.";
        return Refusal::new(StatusCode::FORBIDDEN, why).answer(json);
    }
    if login && !from_m8r(&ctx, &parts) {
        return Refusal::new(StatusCode::FORBIDDEN, "Sign in from m8r's own page.").answer(json);
    }
    if public {
        let answer = next.run(Request::from_parts(parts, body)).await;
        // The documents are the same for everyone. The rest is one client's own.
        if path.starts_with("/.well-known/") {
            return answer;
        }
        return no_store(answer).into_response();
    }

    let entry = if mcp {
        with_token(&ctx, &parts, true).await
    } else {
        entry(&ctx, &parts, json).await
    };
    let Entry { caller, session } = match entry {
        Ok(entry) => entry,
        Err(refusal) if mcp => return refusal.challenge(&ctx, bearer(&parts).is_some()),
        Err(refusal) => return refusal.answer(json),
    };
    if session.is_some() && !from_m8r(&ctx, &parts) {
        let why = if changes(&parts.method) {
            Some(
                "On a session, a request that changes something must come from one of m8r's \
                 own pages.",
            )
        } else if upgrades(&parts) {
            Some("On a session, a WebSocket must come from one of m8r's own pages.")
        } else {
            None
        };
        if let Some(why) = why {
            return Refusal::new(StatusCode::FORBIDDEN, why).answer(json);
        }
    }
    let covered = match &caller {
        // The MCP endpoint's tools look at the scope themselves.
        Caller::Holder { .. } if mcp => true,
        Caller::Holder { agent: true, .. }
            if parts.method == Method::POST && path == "/api/artifacts" =>
        {
            true
        }
        Caller::Holder { scope, .. } => {
            resource(&path).is_none_or(|resource| tokens::covers(scope, resource))
        }
        // The link's token was read for the address that the request asks for.
        Caller::Guest { .. } => true,
    };
    if let (false, Caller::Holder { name, .. }) = (covered, &caller) {
        let why = format!("The token {name} doesn't cover this.");
        return Refusal::new(StatusCode::FORBIDDEN, why).answer(json);
    }

    let guest = caller.is_guest();
    if guest {
        // The caller has the link's token. What comes after gets the address without it,
        // so no log line, error or handler has what opens the run.
        parts.uri = without_token(&parts.uri);
        parts.extensions.insert(OriginalUri(parts.uri.clone()));
    }
    parts.extensions.insert(caller);
    // The guard lets the request through, which is a use of its session when the person
    // made it. What answers gets the session's row: the pages that say who gets in show
    // which session asks.
    if by_the_person(&parts) {
        used(&ctx, session.as_ref()).await;
    }
    if let Some(session) = session {
        parts.extensions.insert(session);
    }
    let answer = next.run(Request::from_parts(parts, body)).await;
    if guest {
        return for_guest(answer);
    }
    // Who gets in, and how: no other site shows these pages in a frame, and nothing keeps them.
    if own || oauth || connections {
        let headers = [(header::CONTENT_SECURITY_POLICY, "frame-ancestors 'none'")];
        return no_store((headers, answer)).into_response();
    }
    answer
}

/// Whether the path is one of the brand's files: a plain name in their folder, with letters,
/// digits, `-`, `_` and `.`, and no `.` at its start. So no path gets by that the file server
/// would read another way: none with `..`, with a folder, or with anything encoded.
fn brand_file(path: &str) -> bool {
    path.strip_prefix(BRAND).is_some_and(|name| {
        !name.is_empty()
            && !name.starts_with('.')
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    })
}

/// The resource that a path is part of, which its caller must cover. A page and the API name
/// it the same way: the path's first part, or the one after `/api`. None: a static file,
/// which is for whoever gets in.
fn resource(path: &str) -> Option<&str> {
    let path = path.strip_prefix('/').unwrap_or(path);
    let (first, rest) = path.split_once('/').unwrap_or((path, ""));
    match first {
        "static" => None,
        "api" => Some(rest.split('/').next().unwrap_or_default()),
        "" => Some("dashboards"),
        page => Some(page),
    }
}

/// A share link opens the run, its HTML artifacts and the run's output stream.
fn shared_run(path: &str) -> Option<i64> {
    if let Some(run) = path.strip_prefix("/api/agent_task_runs/") {
        return run.strip_suffix("/output").unwrap_or(run).parse().ok();
    }
    let run = path.strip_prefix("/agent_task_runs/")?;
    if let Some((run, artifact)) = run.split_once("/artifacts/") {
        artifact.parse::<i64>().ok()?;
        return run.parse().ok();
    }
    run.parse().ok()
}

/// Whether a request with this method changes something.
fn changes(method: &Method) -> bool {
    ![Method::GET, Method::HEAD, Method::OPTIONS].contains(method)
}

/// Whether the request asks for a WebSocket: a browser's handshake is a GET that names it
/// here. Any request that names it counts, whatever else it lacks, so the guard looks at
/// every request that a route can then take for a handshake.
fn upgrades(parts: &Parts) -> bool {
    let named = |value: &header::HeaderValue| {
        let value = String::from_utf8_lossy(value.as_bytes()).to_ascii_lowercase();
        value.contains("websocket")
    };
    parts.headers.get_all(header::UPGRADE).iter().any(named)
}

/// m8r's own origin, as a browser writes one: the scheme, the host and the port of m8r's
/// public address (`settings.url`), with no port when it's the scheme's own. That's
/// `https://m8r.example.com` behind the proxy, and `http://localhost:5150` in development
/// and in the tests.
fn own_origin(ctx: &AppContext) -> Option<String> {
    let url = Settings::from_context(ctx).ok()?.url;
    let origin = Url::parse(&url).ok()?.origin();
    origin.is_tuple().then(|| origin.ascii_serialization())
}

/// Whether the request comes from one of m8r's own pages, as the browser says.
///
/// A browser says how the page's origin compares to the request's (`Sec-Fetch-Site`), and
/// only `same-origin` is one of m8r's pages: the browser compares the scheme, the host and
/// the port. No page's script can write or change that header: a browser refuses a script
/// each header whose name starts with `Sec-`.
///
/// Where a browser doesn't say that, it says where the page is (`Origin`): an old browser,
/// and Chrome when it asks for a WebSocket. That must be m8r's own origin whole (see
/// `own_origin`). What the request says of itself is no measure: behind the proxy m8r sees
/// plain HTTP, and a page on the same host with another scheme or port isn't m8r's.
fn from_m8r(ctx: &AppContext, parts: &Parts) -> bool {
    // As bytes: a `Sec-Fetch-Site` that's no text was still sent, and `Origin` doesn't then
    // decide in its place.
    let said = |name: &str| parts.headers.get(name).map(HeaderValue::as_bytes);
    if let Some(site) = said("sec-fetch-site") {
        return site == b"same-origin";
    }
    match (said("origin"), own_origin(ctx)) {
        (Some(origin), Some(own)) => origin == own.as_bytes(),
        _ => false,
    }
}

/// Whether the person who has the session made the request, as the browser says: one of
/// m8r's own pages sent it, or the person typed its address or picked a bookmark, or it
/// loads a page in a tab, as a link on another site does. What another site's page loads
/// behind the person's back is none of those, so it keeps no session from its idle end. A
/// program that's no browser says nothing, and its request counts.
fn by_the_person(parts: &Parts) -> bool {
    let said = |name: &str| parts.headers.get(name).and_then(|said| said.to_str().ok());
    match said("sec-fetch-site") {
        None | Some("same-origin" | "none") => true,
        Some(_) => said("sec-fetch-dest") == Some("document"),
    }
}

/// How a request gets in to a page, the API or a static file, or why it doesn't.
async fn entry(ctx: &AppContext, parts: &Parts, json: bool) -> std::result::Result<Entry, Refusal> {
    if bearer(parts).is_some() {
        return with_token(ctx, parts, false).await;
    }
    let token = query_token(parts).filter(|_| parts.method == Method::GET);
    if let Some(token) = &token {
        // A share link's token opens its run, session or none.
        match shared(ctx, parts, token) {
            Some((run_id, share)) if share.works() => {
                let token = token.clone();
                return Ok(Entry {
                    caller: Caller::Guest { run_id, token },
                    session: None,
                });
            }
            Some(_) => {
                let why = "That link to a run has expired. Ask for a new one.";
                return Err(Refusal::unknown(why));
            }
            // No share link's token: the request is what it is without it.
            None => {}
        }
    }

    let session = Session::from_parts(parts, ctx)
        .await
        .map_err(|_| Refusal::no_session("m8r couldn't read your session."))?;
    let Some(session) = session_of(ctx, &session).await? else {
        return Err(if json {
            // An API caller is more likely to have a token.
            Refusal::unknown("You need a session, or a token: \"Authorization: Bearer <token>\".")
        } else if token.is_some() {
            Refusal::no_session("That link isn't good. Sign in, or ask for a new one.")
        } else {
            Refusal::no_session("Sign in to continue.")
        });
    };
    let caller = Caller::Holder {
        name: SESSION.to_string(),
        scope: tokens::ALL.to_string(),
        run_id: None,
        agent: false,
    };
    Ok(Entry {
        caller,
        session: Some(session),
    })
}

/// The holder of the token in the request's header, or why the request gets nothing. `mcp`:
/// the request is for the MCP endpoint.
async fn with_token(
    ctx: &AppContext,
    parts: &Parts,
    mcp: bool,
) -> std::result::Result<Entry, Refusal> {
    let Some(token) = bearer(parts) else {
        let why = "Send a token: \"Authorization: Bearer <token>\".";
        return Err(Refusal::unknown(why));
    };
    let holder = |name: String, scope: &str, run_id: Option<i64>, agent: bool| {
        let caller = Caller::Holder {
            name,
            scope: scope.to_string(),
            run_id,
            agent,
        };
        Entry {
            caller,
            session: None,
        }
    };

    // First, since it starts as a token of `tokens` does too.
    if connections::is_token(token) {
        if !mcp {
            let why = "A connection's token works at the MCP endpoint only.";
            return Err(Refusal::unknown(why));
        }
        let at = oauth::Addresses::from_context(ctx).map_err(Refusal::failed_token)?;
        let connection = connections::Model::of_access(&ctx.db, &at.resource(), token)
            .await
            .map_err(Refusal::failed_token)?
            .ok_or_else(|| {
                Refusal::unknown("That token isn't m8r's, or it expired, or its connection ended.")
            })?;
        let name = format!("connection {}", connection.id);
        return Ok(holder(name, &connection.scope, None, false));
    }

    if token.starts_with(tokens::PREFIX) {
        let row = tokens::Model::of(&ctx.db, token)
            .await
            .map_err(Refusal::failed_token)?
            .ok_or_else(|| Refusal::unknown("That token isn't m8r's, or it was revoked."))?;
        return Ok(holder(row.name, &row.scope, None, false));
    }

    // The token of an agent that m8r started: a JWT that names its run, or its turn of a
    // session.
    let secret = &ctx
        .config
        .get_jwt_config()
        .map_err(Refusal::failed_token)?
        .secret;
    let claims = JWT::new(secret)
        .validate(token)
        .ok()
        .map(|data| data.claims.claims);
    let named = |what: &str| {
        let claims = claims.as_ref()?;
        let is = claims.get("use").and_then(Value::as_str) == Some(what);
        claims.get(what).and_then(Value::as_i64).filter(|_| is)
    };
    if let Some(turn_id) = named("turn") {
        let answering = agent_session_turns::Model::is_running(&ctx.db, turn_id)
            .await
            .map_err(Refusal::failed_token)?;
        if !answering {
            return Err(Refusal::unknown("That turn is over, and so is its token."));
        }
        return Ok(holder(format!("turn {turn_id}"), RUN_SCOPE, None, true));
    }
    let run_id =
        named("run").ok_or_else(|| Refusal::unknown("That token isn't m8r's, or it expired."))?;
    let running = agent_task_runs::Model::is_running(&ctx.db, run_id)
        .await
        .map_err(Refusal::failed_token)?;
    if !running {
        return Err(Refusal::unknown("That run is over, and so is its token."));
    }
    Ok(holder(
        format!("run {run_id}"),
        RUN_SCOPE,
        Some(run_id),
        true,
    ))
}

/// The token of an `Authorization: Bearer <token>` header.
fn bearer(parts: &Parts) -> Option<&str> {
    let value = parts.headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    (scheme.eq_ignore_ascii_case("bearer") && !token.trim().is_empty()).then_some(token.trim())
}

/// The run that the request asks for and what its share link's token says, if the request's
/// token is that.
fn shared(ctx: &AppContext, parts: &Parts, token: &str) -> Option<(i64, Share)> {
    let run_id = shared_run(parts.uri.path())?;
    let secret = &ctx.config.get_jwt_config().ok()?.secret;
    Some((run_id, Share::read(secret, run_id, token)?))
}

/// What a guest gets is kept nowhere, and a link on it tells the next site nothing of this
/// address, which holds the token.
fn for_guest(page: Response) -> Response {
    let headers = [
        (header::CACHE_CONTROL, "no-store"),
        (header::REFERRER_POLICY, "no-referrer"),
    ];
    (headers, page).into_response()
}

fn query_token(parts: &Parts) -> Option<String> {
    let pair = parts
        .uri
        .query()?
        .split('&')
        .find(|pair| pair.split('=').next() == Some(TOKEN))?;
    Some(pair.split_once('=')?.1.to_string())
}

/// The address with no `token` in its query, and all else as it was.
fn without_token(uri: &Uri) -> Uri {
    let Some(query) = uri.query() else {
        return uri.clone();
    };
    let rest: Vec<&str> = query
        .split('&')
        .filter(|pair| pair.split('=').next() != Some(TOKEN))
        .collect();
    let mut address = uri.path().to_string();
    if !rest.is_empty() {
        address = format!("{address}?{}", rest.join("&"));
    }
    let mut parts = uri.clone().into_parts();
    // The path alone, if what's left were no address.
    parts.path_and_query = address.parse().or_else(|_| uri.path().parse()).ok();
    Uri::from_parts(parts).unwrap_or_else(|_| Uri::from_static("/"))
}

fn no_store(response: impl IntoResponse) -> impl IntoResponse {
    ([(header::CACHE_CONTROL, "no-store")], response)
}
