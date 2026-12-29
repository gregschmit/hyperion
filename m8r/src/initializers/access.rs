//! One guard decides for every page, API path and static file. Without a session, a token or
//! a share link, a request gets only what the end of this comment lists.
//!
//! Who asks is one of four:
//!
//! - The holder of a session, who covers everything. A passkey or an access link starts a
//!   session. A link carries a short signed token that says when it stops working. Opening it
//!   starts a session (Loco's signed cookie, which the server stops accepting after
//!   `auth.session.max_age`), and redirects to the same address without the token.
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
//! `/tasks` and `/api/tasks` are both `tasks`. A scope names the resources that it covers.
//!
//! A browser sends a session's cookie with every request to m8r, whichever site's page makes
//! the request. So on a session, a request that changes something must come from one of
//! m8r's own pages. So must one that asks for a WebSocket: it's a GET, and what then goes
//! over it changes things. A token is in a header, which no other site can make a browser
//! send.
//!
//! The MCP endpoint (`/mcp`) takes a token and nothing else: its clients aren't browsers. Its
//! tools look at the token's scope themselves. When it refuses, it says where an OAuth client
//! learns how to get a token.
//!
//! What's public, and why:
//!
//! - `POST /passkeys/login/start` and `/finish`: sign-in starts with no session.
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
//! (`/oauth/authorize`) takes a session and nothing else, like the passkeys: a token can't
//! approve a connection.

use std::{collections::HashSet, time::Duration};

use async_trait::async_trait;
use axum::{
    extract::{Request, State},
    http::{header, request::Parts, HeaderMap, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    Json, Router as AxumRouter,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use loco_rs::prelude::Session;
use loco_rs::{
    app::{AppContext, Initializer},
    auth::{
        cookies::{self, CookieOptions, SignedCookies},
        jwt::JWT,
    },
    hash, Error, Result,
};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use crate::{
    controllers::{oauth, passkeys},
    models::{connections, runs, tokens, used_links},
    settings::Settings,
    views,
};

/// The query parameter that carries a link's token: an access link's, or a share link's.
const TOKEN: &str = "token";

/// How much of an HMAC-SHA256 a link's token carries. Half of it is plenty to keep anyone
/// without the secret from making one, and it keeps a link short.
const SEAL: usize = 16;

/// How long a run's share link works.
pub const SHARE_LIMIT: Duration = Duration::from_secs(72 * 60 * 60);

/// m8r has one account.
pub(crate) const USER: &str = "m8r";

/// What the holder of a session is called, where a token's holder is called by the token's
/// name.
const SESSION: &str = "session";

/// A run can keep the watchlist. The guard also lets it publish artifacts.
const RUN_SCOPE: &str = "watchlist_items";

/// Where the brand's files are served, from `assets/static/brand`. They're for anyone.
const BRAND: &str = "/static/brand/";

/// Who makes a request. The guard puts it in the request, for what answers.
/// Keep this out of debug logs because a guest carries the share token.
#[derive(Clone)]
pub enum Caller {
    /// Someone who covers a scope (see `tokens::covers`): the holder of a session, called
    /// `session`, or of a token, called by the token's name, or `run <id>` for a run's own.
    Holder {
        name: String,
        scope: String,
        /// Only a verified run token carries this, regardless of a token's name.
        run_id: Option<i64>,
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
}

pub struct AccessInitializer;

#[async_trait]
impl Initializer for AccessInitializer {
    fn name(&self) -> String {
        "access".to_string()
    }

    async fn after_routes(&self, router: AxumRouter, ctx: &AppContext) -> Result<AxumRouter> {
        ctx.shared_store.insert(passkeys::Challenges::default());
        ctx.shared_store.insert(SignOuts::default());
        Ok(router.layer(middleware::from_fn_with_state(ctx.clone(), guard)))
    }
}

/// The sessions that signed out, each as `session_of` names it. What stays open long after
/// its request looks here (see `SignedOut`). The list is in memory, and grows by one for a
/// session that signs out: it goes when the pages stop, as what they left open does.
#[derive(Clone, Default)]
struct SignOuts(watch::Sender<HashSet<String>>);

/// What an access link's token says: whether the link works one time, when it stops working,
/// and a name of its own, by which `used_links` knows a one-time link that was used.
#[derive(Debug, PartialEq, Eq)]
struct Link {
    once: bool,
    /// In seconds since 1970.
    expires: u32,
    name: [u8; Link::NAME],
}

impl Link {
    const NAME: usize = 8;
    /// The bytes that say the three things above.
    const FACTS: usize = 1 + 4 + Self::NAME;

    /// The token: the facts and their seal, as text that fits in an address. 29 bytes, so 39
    /// characters, where a JWT of the same has some 250.
    fn token(&self, secret: &str) -> Option<String> {
        let mut bytes = vec![u8::from(self.once)];
        bytes.extend(self.expires.to_be_bytes());
        bytes.extend(self.name);
        let seal = Self::seal(secret, &bytes)?.finalize().into_bytes();
        bytes.extend(&seal[..SEAL]);
        Some(URL_SAFE_NO_PAD.encode(bytes))
    }

    /// Read a token that m8r made with this secret. Any other text is none.
    fn read(secret: &str, token: &str) -> Option<Self> {
        let bytes = URL_SAFE_NO_PAD.decode(token).ok()?;
        if bytes.len() != Self::FACTS + SEAL {
            return None;
        }
        let (facts, seal) = bytes.split_at(Self::FACTS);
        // In constant time: the answer mustn't say how much of a guess was right.
        Self::seal(secret, facts)?
            .verify_truncated_left(seal)
            .ok()?;
        Some(Self {
            once: facts[0] == 1,
            expires: u32::from_be_bytes(facts[1..5].try_into().ok()?),
            name: facts[5..].try_into().ok()?,
        })
    }

    /// The HMAC of a link's facts under m8r's secret. Its first words keep it apart from
    /// anything else that the secret signs.
    fn seal(secret: &str, facts: &[u8]) -> Option<Hmac<Sha256>> {
        let mut seal = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).ok()?;
        seal.update(b"m8r access link\n");
        seal.update(facts);
        Some(seal)
    }
}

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
    /// from an access link's.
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

/// Make an access link that works for `seconds`, any number of times or just `once`.
///
/// # Errors
/// When the JWT settings, which hold m8r's secret, are missing.
pub fn link(ctx: &AppContext, seconds: u64, once: bool) -> Result<String> {
    let mut name = [0; Link::NAME];
    name.copy_from_slice(hash::random_string(Link::NAME).as_bytes());
    let link = Link {
        once,
        expires: expiry(seconds),
        name,
    };
    let token = link
        .token(&ctx.config.get_jwt_config()?.secret)
        .ok_or_else(|| Error::string("m8r couldn't sign the link"))?;
    let url = Settings::from_context(ctx)?.url;
    Ok(format!("{}/?{TOKEN}={token}", url.trim_end_matches('/')))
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
        "{}/runs/{run_id}?{TOKEN}={token}",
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
/// WebSocket does: a session ends, and a token can be revoked.
pub async fn covers_now(ctx: &AppContext, headers: &HeaderMap, resource: &str) -> bool {
    match entry(ctx, &sent(headers), true).await {
        Ok(Entry::Caller { caller, .. }) => caller.covers(resource),
        Ok(Entry::SignedIn(_)) | Err(_) => false,
    }
}

/// Which session these headers have: the SHA-256 of what its cookie says, if the cookie's
/// signature holds. A cookie says who signed in and the second at which the session ends,
/// and no more. So two sessions that started in the same second are one here.
fn session_of(ctx: &AppContext, headers: &HeaderMap) -> Option<String> {
    let key = cookies::key(ctx).ok()?;
    let jar = SignedCookies::from_headers(headers, key, CookieOptions::from_config(&ctx.config));
    let cookie = jar.get(&Session::cookie_name(ctx))?;
    Some(format!("{:x}", Sha256::digest(cookie.value().as_bytes())))
}

/// Remember that the session of these headers signed out, and tell what it left open.
pub fn signed_out(ctx: &AppContext, headers: &HeaderMap) {
    let sign_outs = ctx.shared_store.get::<SignOuts>();
    let (Some(sign_outs), Some(session)) = (sign_outs, session_of(ctx, headers)) else {
        return;
    };
    sign_outs.0.send_modify(|gone| {
        gone.insert(session);
    });
}

/// Whether the session of a request signed out, for what the request leaves open, as a
/// WebSocket.
///
/// A session is a cookie that the browser keeps, and no table holds it. The browser forgets
/// the cookie at a sign-out, but a copy of it still reads as good until it expires (see
/// `covers_now`). So m8r remembers which sessions signed out, for as long as it runs. A
/// token's holder never signs out.
#[derive(Clone)]
pub struct SignedOut {
    session: Option<String>,
    sign_outs: Option<watch::Receiver<HashSet<String>>>,
}

impl SignedOut {
    /// For whoever sent these headers.
    #[must_use]
    pub fn of(ctx: &AppContext, headers: &HeaderMap) -> Self {
        let by_token = bearer(&sent(headers)).is_some();
        let sign_outs = ctx.shared_store.get::<SignOuts>();
        Self {
            session: session_of(ctx, headers).filter(|_| !by_token),
            sign_outs: sign_outs.map(|all| all.0.subscribe()),
        }
    }

    #[must_use]
    pub fn yet(&self) -> bool {
        let (Some(session), Some(sign_outs)) = (&self.session, &self.sign_outs) else {
            return false;
        };
        sign_outs.borrow().contains(session)
    }

    /// Wait until the session signs out.
    pub async fn wait(&mut self) {
        let (Some(session), Some(sign_outs)) = (&self.session, &mut self.sign_outs) else {
            return std::future::pending().await;
        };
        // An error says that the list is gone, and so are the pages.
        let _ = sign_outs.wait_for(|gone| gone.contains(session)).await;
    }
}

/// Make the token that lets run `run_id` use the API. It works while the run is running, and
/// for `seconds` at most.
///
/// # Errors
/// When the JWT settings are missing, or the secret isn't base64.
pub fn run_token(ctx: &AppContext, run_id: i64, seconds: u64) -> Result<String> {
    let mut claims = Map::new();
    claims.insert("use".to_string(), json!("run"));
    claims.insert("run".to_string(), json!(run_id));
    JWT::new(&ctx.config.get_jwt_config()?.secret)
        .generate_token(seconds, hash::random_string(20), claims)
        .map_err(|err| Error::string(&err.to_string()))
}

/// How a request got in.
enum Entry {
    /// Someone m8r knows. `cookie`: a session's cookie says who, and a browser sends that by
    /// itself.
    Caller { caller: Caller, cookie: bool },
    /// An access link, which started a session. The answer sends the browser to the same
    /// address without the token.
    SignedIn(Response),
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

    /// For someone with no session, or with a link that starts none: how to get a session.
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

    fn failed<E>(_: E) -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "m8r couldn't check the token.",
        )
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
        "/passkeys/login/start" | "/passkeys/login/finish" | "/oauth/token" => {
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
    let passkeys = path == "/passkeys" || path.starts_with("/passkeys/");
    let oauth = path.starts_with("/oauth/");
    let connections = path == "/connections" || path.starts_with("/connections/");
    let public = public(&parts.method, &path);
    let login = public && passkeys;
    let json = login
        || path.starts_with("/passkeys/register/")
        || mcp
        || path == "/api"
        || path.starts_with("/api/");

    // Even an all-scope API token can't manage passkeys or approve a connection.
    if passkeys && bearer(&parts).is_some() {
        return Refusal::new(StatusCode::FORBIDDEN, "Use a browser session for passkeys.")
            .answer(json);
    }
    if oauth && !public && bearer(&parts).is_some() {
        let why = "Use a browser session to approve a connection.";
        return Refusal::new(StatusCode::FORBIDDEN, why).answer(json);
    }
    if login && !from_m8r(&parts) {
        return Refusal::new(StatusCode::FORBIDDEN, "Sign in from m8r's own page.").answer(true);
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
    let (caller, cookie) = match entry {
        Ok(Entry::Caller { caller, cookie }) => (caller, cookie),
        Ok(Entry::SignedIn(redirect)) => return redirect,
        Err(refusal) if mcp => return refusal.challenge(&ctx, bearer(&parts).is_some()),
        Err(refusal) => return refusal.answer(json),
    };
    if cookie && !from_m8r(&parts) {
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
        Caller::Holder {
            run_id: Some(_), ..
        } if parts.method == Method::POST && path == "/api/artifacts" => true,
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
    parts.extensions.insert(caller);
    let answer = next.run(Request::from_parts(parts, body)).await;
    if guest {
        return for_guest(answer);
    }
    // Who gets in, and how: no other site shows these pages in a frame, and nothing keeps them.
    if passkeys || oauth || connections {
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
        "watchlist" => Some("watchlist_items"),
        page => Some(page),
    }
}

/// A share link opens the run, its HTML artifacts and the run's output stream.
fn shared_run(path: &str) -> Option<i64> {
    if let Some(run) = path.strip_prefix("/api/runs/") {
        return run.strip_suffix("/output").unwrap_or(run).parse().ok();
    }
    let run = path.strip_prefix("/runs/")?;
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

/// Whether the request comes from one of m8r's own pages, as the browser says. A browser
/// says how the page's site compares to the request's (`Sec-Fetch-Site`). An old one, or one
/// that doesn't trust the address, says only where the page is (`Origin`): that must be
/// where the request goes (`Host`).
fn from_m8r(parts: &Parts) -> bool {
    let said = |name: &str| parts.headers.get(name).and_then(|said| said.to_str().ok());
    if let Some(site) = said("sec-fetch-site") {
        return site == "same-origin";
    }
    let (Some(origin), Some(host)) = (said("origin"), said("host")) else {
        return false;
    };
    origin
        .split_once("://")
        .is_some_and(|(_, place)| place == host)
}

/// How a request gets in to a page, the API or a static file, or why it doesn't.
async fn entry(ctx: &AppContext, parts: &Parts, json: bool) -> std::result::Result<Entry, Refusal> {
    if bearer(parts).is_some() {
        return with_token(ctx, parts, false).await;
    }
    let session = Session::from_parts(parts, ctx)
        .await
        .map_err(|_| Refusal::no_session("m8r couldn't read your session."))?;

    if parts.method == Method::GET {
        if let Some(token) = query_token(parts) {
            // A share link's token opens its run, session or none.
            match shared(ctx, parts, &token) {
                Some((run_id, share)) if share.works() => {
                    let caller = Caller::Guest { run_id, token };
                    return Ok(Entry::Caller {
                        caller,
                        cookie: false,
                    });
                }
                Some(_) => {
                    let why = "That link to a run has expired. Ask for a new one.";
                    return Err(Refusal::unknown(why));
                }
                None => {}
            }
            redeem(ctx, &token).await.map_err(Refusal::no_session)?;
            let session = session.renew().set_user_id(USER);
            let redirect = no_store(Redirect::to(&without_token(parts)));
            return Ok(Entry::SignedIn((session, redirect).into_response()));
        }
    }

    if session.user_id().is_none() {
        // An API caller is more likely to have a token.
        return Err(if json {
            Refusal::unknown("You need a session, or a token: \"Authorization: Bearer <token>\".")
        } else {
            Refusal::no_session("Sign in to continue.")
        });
    }
    let caller = Caller::Holder {
        name: SESSION.to_string(),
        scope: tokens::ALL.to_string(),
        run_id: None,
    };
    Ok(Entry::Caller {
        caller,
        cookie: true,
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
    let holder = |name: String, scope: &str, run_id| {
        let caller = Caller::Holder {
            name,
            scope: scope.to_string(),
            run_id,
        };
        Entry::Caller {
            caller,
            cookie: false,
        }
    };

    // First, since it starts as a token of `tokens` does too.
    if connections::is_token(token) {
        if !mcp {
            let why = "A connection's token works at the MCP endpoint only.";
            return Err(Refusal::unknown(why));
        }
        let at = oauth::Addresses::from_context(ctx).map_err(Refusal::failed)?;
        let connection = connections::Model::of_access(&ctx.db, &at.resource(), token)
            .await
            .map_err(Refusal::failed)?
            .ok_or_else(|| {
                Refusal::unknown("That token isn't m8r's, or it expired, or its connection ended.")
            })?;
        let name = format!("connection {}", connection.id);
        return Ok(holder(name, &connection.scope, None));
    }

    if token.starts_with(tokens::PREFIX) {
        let row = tokens::Model::of(&ctx.db, token)
            .await
            .map_err(Refusal::failed)?
            .ok_or_else(|| Refusal::unknown("That token isn't m8r's, or it was revoked."))?;
        return Ok(holder(row.name, &row.scope, None));
    }

    // A run's own token: a JWT that names the run.
    let secret = &ctx.config.get_jwt_config().map_err(Refusal::failed)?.secret;
    let claims = JWT::new(secret)
        .validate(token)
        .ok()
        .map(|data| data.claims);
    let run_id = claims
        .filter(|claims| claims.claims.get("use").and_then(Value::as_str) == Some("run"))
        .and_then(|claims| claims.claims.get("run").and_then(Value::as_i64))
        .ok_or_else(|| Refusal::unknown("That token isn't m8r's, or it expired."))?;
    let running = runs::Model::is_running(&ctx.db, run_id)
        .await
        .map_err(Refusal::failed)?;
    if !running {
        return Err(Refusal::unknown("That run is over, and so is its token."));
    }
    Ok(holder(format!("run {run_id}"), RUN_SCOPE, Some(run_id)))
}

/// The token of an `Authorization: Bearer <token>` header.
fn bearer(parts: &Parts) -> Option<&str> {
    let value = parts.headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    (scheme.eq_ignore_ascii_case("bearer") && !token.trim().is_empty()).then_some(token.trim())
}

/// Check an access link's token. A single-use token is used up here.
async fn redeem(ctx: &AppContext, token: &str) -> std::result::Result<(), String> {
    let expired = "That access link has expired, or was never good.";
    let secret = &ctx.config.get_jwt_config().map_err(|_| expired)?.secret;
    let link = Link::read(secret, token).ok_or(expired)?;
    let expires = DateTime::<Utc>::from_timestamp(link.expires.into(), 0).ok_or(expired)?;
    if Utc::now() > expires {
        return Err(expired.to_string());
    }
    if link.once {
        let name = String::from_utf8_lossy(&link.name);
        let fresh = used_links::Model::spend(&ctx.db, &name, expires)
            .await
            .map_err(|_| "m8r couldn't check that access link.")?;
        if !fresh {
            return Err("That access link works one time, and it was used.".to_string());
        }
    }
    Ok(())
}

/// The run that the request asks for and what its share link's token says, if the request's
/// token is that. None: it may be an access link's token.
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

/// The request's own path and query, with the token taken out.
fn without_token(parts: &Parts) -> String {
    let query: Vec<&str> = parts
        .uri
        .query()
        .unwrap_or_default()
        .split('&')
        .filter(|pair| !pair.is_empty() && pair.split('=').next() != Some(TOKEN))
        .collect();
    if query.is_empty() {
        parts.uri.path().to_string()
    } else {
        format!("{}?{}", parts.uri.path(), query.join("&"))
    }
}

fn no_store(response: impl IntoResponse) -> impl IntoResponse {
    ([(header::CACHE_CONTROL, "no-store")], response)
}
