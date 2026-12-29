//! OAuth for the MCP endpoint: m8r is the authorization server of its own `/mcp`, as the MCP
//! specification of 2026-07-28 has it.
//!
//! A client that the MCP endpoint refuses reads two documents to learn where to sign in. It
//! says who it is by its `client_id`: the HTTPS address of a document that describes it (a
//! Client ID Metadata Document). Nobody registers a client. The client sends the owner's
//! browser to `/oauth/authorize`, where m8r reads the client's document, and the owner
//! approves a scope or denies the request. The browser goes back to the client with a code,
//! and the client exchanges the code for tokens at `/oauth/token`.
//!
//! Anyone can ask for the two documents and for tokens: a client has no token yet when it
//! does (see `initializers::access`). Neither keeps anything, and a request for tokens is
//! small. Only the owner, in a session, gets the consent page, and only then does m8r read a
//! client's document or keep a client.

#![allow(clippy::missing_errors_doc)]

use std::collections::BTreeMap;

use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, RawQuery},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    Extension,
};
use loco_rs::prelude::*;
use serde::Deserialize;
use serde_json::json;
use url::{form_urlencoded, Url};

use crate::{
    fetch,
    initializers::access::{self, Caller},
    models::{
        connections::{self, Approval, Exchange, Problem, Refresh, Tokens, SCOPES},
        oauth_clients, sessions,
    },
    settings::Settings,
    views,
};

/// How long a client's request for tokens can be.
const BODY_LIMIT: usize = 16 * 1024;

/// The `error` of a request that m8r can't read (OAuth 2.1).
const REQUEST: &str = "invalid_request";

/// The parameters that m8r reads: of a request for the consent page, and of a request for
/// tokens. The last three of the second are a client's proof, which m8r refuses.
const AUTHORIZE: [&str; 8] = [
    "response_type",
    "client_id",
    "redirect_uri",
    "state",
    "scope",
    "code_challenge",
    "code_challenge_method",
    "resource",
];
const TOKEN: [&str; 10] = [
    "grant_type",
    "code",
    "client_id",
    "code_verifier",
    "refresh_token",
    "scope",
    "resource",
    "client_secret",
    "client_assertion",
    "client_assertion_type",
];

/// Where a client finds the parts of m8r's OAuth. They all follow from `settings.url`.
pub struct Addresses {
    /// m8r as an authorization server: its address, with no `/` at its end.
    pub issuer: String,
}

impl Addresses {
    pub fn from_context(ctx: &AppContext) -> Result<Self> {
        let url = Settings::from_context(ctx)?.url;
        Ok(Self {
            issuer: url.trim_end_matches('/').to_string(),
        })
    }

    /// The MCP endpoint: the resource that a connection is for.
    #[must_use]
    pub fn resource(&self) -> String {
        format!("{}/mcp", self.issuer)
    }

    /// The document that names the MCP endpoint's authorization server. A client learns this
    /// address from the endpoint's refusal.
    #[must_use]
    pub fn resource_metadata(&self) -> String {
        format!("{}/.well-known/oauth-protected-resource/mcp", self.issuer)
    }
}

/// The scopes that a client can ask for.
fn scopes() -> Vec<&'static str> {
    connections::offered(None)
}

/// What the MCP endpoint is, and who gives its tokens (RFC 9728).
#[debug_handler]
async fn protected_resource(State(ctx): State<AppContext>) -> Result<Response> {
    let at = Addresses::from_context(&ctx)?;
    format::json(json!({
        "resource": at.resource(),
        "authorization_servers": [at.issuer],
        "scopes_supported": scopes(),
        "bearer_methods_supported": ["header"],
        "resource_name": "m8r",
    }))
}

/// How m8r gives tokens (RFC 8414).
#[debug_handler]
async fn authorization_server(State(ctx): State<AppContext>) -> Result<Response> {
    let Addresses { issuer } = Addresses::from_context(&ctx)?;
    format::json(json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}/oauth/authorize"),
        "token_endpoint": format!("{issuer}/oauth/token"),
        "scopes_supported": scopes(),
        "response_types_supported": ["code"],
        "response_modes_supported": ["query"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        // No client has a secret, and a client's `client_id` is the address of its document.
        // A client such as Claude looks for both of these before it names itself that way,
        // and m8r has no registration for it to turn to.
        "token_endpoint_auth_methods_supported": ["none"],
        "code_challenge_methods_supported": ["S256"],
        "client_id_metadata_document_supported": true,
        "authorization_response_iss_parameter_supported": true,
    }))
}

/// A refusal in OAuth's shape, for a client to read.
fn refused(problem: &Problem) -> Response {
    let body = json!({
        "error": problem.error,
        "error_description": problem.description,
    });
    (StatusCode::BAD_REQUEST, Json(body)).into_response()
}

/// The parameters of a request that m8r knows. A client gives each of them once at most, and
/// m8r ignores every other parameter (OAuth 2.1, section 3.1).
struct Params(BTreeMap<String, String>);

impl Params {
    /// Err: a parameter of `known` is there twice, so m8r can't tell which one counts.
    fn read(encoded: &[u8], known: &[&str]) -> std::result::Result<Self, Problem> {
        let mut params = BTreeMap::new();
        for (name, value) in form_urlencoded::parse(encoded) {
            if !known.contains(&name.as_ref()) {
                continue;
            }
            if params
                .insert(name.to_string(), value.into_owned())
                .is_some()
            {
                let why = format!("The request has {name} more than once.");
                return Err(Problem::new(REQUEST, why));
            }
        }
        Ok(Self(params))
    }

    /// A parameter that's there and isn't blank.
    fn get(&self, name: &str) -> Option<&str> {
        let value = self.0.get(name)?;
        (!value.is_empty()).then_some(value.as_str())
    }
}

/// Why a request for tokens gets none when the client says who it is with a proof: an
/// `Authorization` header, a secret, or a signed assertion. No client of m8r has a secret, so
/// m8r can check no proof, and a client that brings one gets no tokens as if the proof were
/// good (OAuth 2.1, section 3.2.2).
fn unproven() -> Problem {
    let why = "m8r takes public clients only, and it can check no client's proof. Send no \
               Authorization header, no client_secret and no client_assertion.";
    Problem::new("invalid_client", why)
}

/// The refusal of a request for tokens that has an `Authorization` header. It names the
/// scheme that the client used (OAuth 2.1, section 3.2.4). None: the request has no such
/// header.
fn challenged(headers: &HeaderMap) -> Option<Response> {
    let said = headers.get(header::AUTHORIZATION)?;
    // A scheme is a token of HTTP (RFC 9110). Anything else gets the scheme of a secret.
    let tchar = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
    let token = |scheme: &&str| !scheme.is_empty() && scheme.bytes().all(tchar);
    let scheme = said.to_str().ok().and_then(|said| said.split(' ').next());
    let challenge = format!("{} realm=\"m8r\"", scheme.filter(token).unwrap_or("Basic"));
    let mut answer = refused(&unproven());
    *answer.status_mut() = StatusCode::UNAUTHORIZED;
    if let Ok(challenge) = HeaderValue::from_str(&challenge) {
        answer
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, challenge);
    }
    Some(answer)
}

/// A client exchanges a code or a refresh token for tokens. What it sends is its proof: the
/// code with the verifier of its challenge, or a refresh token that nobody used.
#[debug_handler]
async fn token(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    remote: RemoteIP,
    body: Bytes,
) -> Result<Response> {
    let resource = Addresses::from_context(&ctx)?.resource();
    // First: the header's answer is its own, whatever else is wrong with the request.
    if let Some(answer) = challenged(&headers) {
        return Ok(answer);
    }
    let params = match Params::read(&body, &TOKEN) {
        Ok(params) => params,
        Err(problem) => return Ok(refused(&problem)),
    };
    let proof = ["client_secret", "client_assertion", "client_assertion_type"];
    if proof.iter().any(|name| params.get(name).is_some()) {
        return Ok(refused(&unproven()));
    }
    let tokens = match issue(&ctx, &resource, &params).await? {
        Ok(tokens) => tokens,
        Err(problem) => {
            if let Some(connection_id) = problem.ended {
                // Why, in the model's words: a code or a refresh token that was used
                // before, for one.
                let from = access::address(remote);
                let why = &problem.description;
                tracing::info!(%from, connection_id, "A connection ended: {why}");
            }
            return Ok(refused(&problem));
        }
    };
    format::json(json!({
        "access_token": tokens.access_token,
        "token_type": "Bearer",
        "expires_in": tokens.expires_in,
        "refresh_token": tokens.refresh_token,
        "scope": tokens.scope,
    }))
}

async fn issue(
    ctx: &AppContext,
    resource: &str,
    params: &Params,
) -> Result<std::result::Result<Tokens, Problem>> {
    let needs = |what: &str| {
        Ok(Err(Problem::new(
            REQUEST,
            format!("The request needs {what}."),
        )))
    };
    // m8r's secret seals each refresh token.
    let secret = ctx.config.get_jwt_config()?.secret.as_str();
    match params.get("grant_type") {
        Some("authorization_code") => {
            let (Some(code), Some(client_id), Some(code_verifier)) = (
                params.get("code"),
                params.get("client_id"),
                params.get("code_verifier"),
            ) else {
                return needs("code, client_id and code_verifier");
            };
            let exchange = Exchange {
                code,
                client_id,
                code_verifier,
                resource: params.get("resource"),
            };
            Ok(connections::Model::exchange(&ctx.db, resource, secret, &exchange).await?)
        }
        Some("refresh_token") => {
            let Some(refresh_token) = params.get("refresh_token") else {
                return needs("refresh_token");
            };
            let refresh = Refresh {
                refresh_token,
                client_id: params.get("client_id"),
                scope: params.get("scope"),
                resource: params.get("resource"),
            };
            Ok(connections::Model::refresh(&ctx.db, resource, secret, &refresh).await?)
        }
        Some(_) => {
            let why = "m8r gives tokens for an authorization_code or a refresh_token only.";
            Ok(Err(Problem::new("unsupported_grant_type", why)))
        }
        None => needs("grant_type"),
    }
}

/// What a client asks of the owner: the query of the address that it sent the browser to,
/// with its parts checked.
struct Asked {
    client: oauth_clients::Model,
    /// The request's query, with the redirect URI in it if the client left that out.
    query: String,
    /// Where the browser goes back, as the client wrote it and as a URL.
    redirect_uri: String,
    redirect: Url,
    state: Option<String>,
    /// As the client wrote it. None: it named no scope.
    scope: Option<String>,
    code_challenge: String,
    /// The MCP endpoint's address.
    resource: String,
    issuer: String,
}

impl Asked {
    /// The client's address for the browser, with `answer` in its query, and with who
    /// answers (RFC 9207).
    fn back(&self, answer: &[(&str, &str)]) -> String {
        let mut url = self.redirect.clone();
        {
            let mut query = url.query_pairs_mut();
            query.extend_pairs(answer);
            if let Some(state) = &self.state {
                query.append_pair("state", state);
            }
            query.append_pair("iss", &self.issuer);
        }
        url.into()
    }

    /// The host that the browser goes back to.
    fn redirect_host(&self) -> &str {
        self.redirect.host_str().unwrap_or_default()
    }
}

/// Why a request for the consent page gets no consent page.
enum Stop {
    /// m8r can't tell who asks, or where the answer goes. Only the owner learns why.
    Here(String),
    /// The request is wrong in another way: the client's to fix. m8r has no reason to trust
    /// the client's address, so the owner decides whether the browser goes there with this.
    Back {
        why: String,
        location: String,
        host: String,
    },
}

/// Read and check a request for the consent page. `policy`: read the client's document now,
/// if it has one, as the policy allows. None: go by what m8r kept of the client.
async fn asked(
    ctx: &AppContext,
    policy: Option<&fetch::Policy>,
    query: Option<&str>,
) -> Result<std::result::Result<Asked, Stop>> {
    let here = |why: String| Ok(Err(Stop::Here(why)));
    let params = match Params::read(query.unwrap_or_default().as_bytes(), &AUTHORIZE) {
        Ok(params) => params,
        Err(problem) => return here(problem.description),
    };
    let Some(client_id) = params.get("client_id") else {
        return here("The request names no client: it has no client_id.".to_string());
    };
    let url = match oauth_clients::document(client_id) {
        Ok(url) => url,
        Err(why) => return here(why),
    };
    let client = if let Some(policy) = policy {
        let document = match fetch::document(&url, policy).await {
            Ok(document) => document,
            Err(why) => {
                return here(format!(
                    "m8r couldn't read the client's document at {client_id}. {why}"
                ))
            }
        };
        match oauth_clients::Model::fetched(&ctx.db, client_id, &document).await? {
            Ok(client) => client,
            Err(why) => {
                return here(format!(
                    "m8r doesn't take the client's document at {client_id}. {why}"
                ))
            }
        }
    } else {
        let Some(client) = oauth_clients::Model::shown(&ctx.db, client_id).await? else {
            return here(
                "m8r read this client's document more than a day ago, or never. Connect again \
                 from the client."
                    .to_string(),
            );
        };
        client
    };
    // A client that has one redirect URI needn't name it. The consent page then names it in
    // the address of its form, so the owner's answer is for the address that the page showed,
    // whatever the client's document says by then.
    let named = params.get("redirect_uri");
    let only = client.only_redirect_uri().filter(|_| policy.is_some());
    let Some(redirect_uri) = named.or(only) else {
        let why = if policy.is_some() {
            "The request doesn't say where the browser goes back: it has no redirect_uri, and \
             the client has more than one."
        } else {
            "The answer doesn't say where the browser goes back: it has no redirect_uri. \
             Connect again from the client."
        };
        return here(why.to_string());
    };
    let redirect_uri = redirect_uri.to_string();
    let query = if named.is_some() {
        query.unwrap_or_default().to_string()
    } else {
        // In place of a blank one, if the request has that.
        let mut all = params.0.clone();
        all.insert("redirect_uri".to_string(), redirect_uri.clone());
        form_urlencoded::Serializer::new(String::new())
            .extend_pairs(&all)
            .finish()
    };
    let redirect = Url::parse(&redirect_uri).ok();
    let Some(redirect) = redirect.filter(|_| client.redirects_to(&redirect_uri)) else {
        return here(format!(
            "The client may not have the browser sent to {redirect_uri}: that isn't one of its \
             redirect URIs."
        ));
    };

    let at = Addresses::from_context(ctx)?;
    let asked = Asked {
        client,
        query,
        redirect_uri,
        redirect,
        state: params.get("state").map(str::to_string),
        scope: params.get("scope").map(str::to_string),
        code_challenge: params.get("code_challenge").unwrap_or_default().to_string(),
        resource: at.resource(),
        issuer: at.issuer,
    };
    let back = |problem: Problem| {
        let answer = [
            ("error", problem.error),
            ("error_description", problem.description.as_str()),
        ];
        let stop = Stop::Back {
            location: asked.back(&answer),
            host: asked.redirect_host().to_string(),
            why: problem.description.clone(),
        };
        Ok(Err(stop))
    };
    let response_type = "m8r gives a code and nothing else: response_type must be code.";
    match params.get("response_type") {
        Some("code") => {}
        Some(_) => return back(Problem::new("unsupported_response_type", response_type)),
        None => return back(Problem::new(REQUEST, response_type)),
    }
    let s256 = params.get("code_challenge_method") == Some("S256");
    if !s256 || !connections::is_challenge(&asked.code_challenge) {
        let why = "The request needs a code_challenge of the method S256.";
        return back(Problem::new(REQUEST, why));
    }
    // The client says which resource its tokens are for (RFC 8707), and m8r has the one.
    let resource = params.get("resource");
    if !resource.is_some_and(|resource| connections::is_resource(&asked.resource, resource)) {
        let why = format!(
            "The request needs a resource, and m8r gives tokens for {} only.",
            asked.resource
        );
        return back(Problem::new("invalid_target", why));
    }
    if connections::offered(asked.scope.as_deref()).is_empty() {
        let why = format!("m8r has these scopes: {}.", scopes().join(" "));
        return back(Problem::new("invalid_scope", why));
    }
    Ok(Ok(asked))
}

/// The consent page: who asks, where the browser goes back, and for what. `problem`: why
/// the owner's last answer did nothing.
async fn consent(
    v: &TeraView,
    ctx: &AppContext,
    caller: &Caller,
    asked: &Asked,
    problem: Option<String>,
) -> Result<Response> {
    let offered = connections::offered(asked.scope.as_deref());
    let scopes: Vec<_> = SCOPES
        .iter()
        .filter(|(name, _)| offered.contains(name))
        .map(|(name, description)| json!({ "name": name, "description": description }))
        .collect();
    let data = json!({
        "client_name": asked.client.client_name,
        "client_id": asked.client.client_id,
        // Of the client's document: who the client is.
        "host": asked.client.host(),
        // Whether the answer goes to the computer that the browser runs on.
        "is_local": oauth_clients::is_local(&asked.redirect_uri),
        "redirect_uri": asked.redirect_uri,
        "redirect_host": asked.redirect_host(),
        "scopes": scopes,
        "query": asked.query,
        "has_problem": problem.is_some(),
        "problem": problem.unwrap_or_default(),
        "days": connections::REFRESH_LIFETIME.num_days(),
    });
    views::page(v, ctx, caller, "oauth/authorize.html", "settings", data).await
}

/// The page that says why there's no consent page.
async fn stopped(v: &TeraView, ctx: &AppContext, caller: &Caller, stop: Stop) -> Result<Response> {
    let data = match stop {
        Stop::Here(why) => json!({ "why": why, "location": "", "host": "" }),
        Stop::Back {
            why,
            location,
            host,
        } => json!({ "why": why, "location": location, "host": host }),
    };
    let page = views::page(v, ctx, caller, "oauth/stopped.html", "settings", data).await?;
    Ok((StatusCode::BAD_REQUEST, page).into_response())
}

/// A client sent the owner's browser here, to ask for a connection.
#[debug_handler]
async fn authorize(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    SharedStore(policy): SharedStore<fetch::Policy>,
    RawQuery(query): RawQuery,
) -> Result<Response> {
    match asked(&ctx, Some(&policy), query.as_deref()).await? {
        Ok(asked) => consent(&v, &ctx, &caller, &asked, None).await,
        Err(stop) => stopped(&v, &ctx, &caller, stop).await,
    }
}

/// The owner's answer on the consent page.
#[derive(Debug, Deserialize)]
struct Answer {
    decision: String,
    /// The scopes that the owner left checked.
    #[serde(default)]
    scope: Vec<String>,
}

/// Send the browser to the client, as the answer to its request.
fn redirect(location: &str) -> Response {
    (StatusCode::SEE_OTHER, [(header::LOCATION, location)]).into_response()
}

/// The owner approved or denied. Either way, the browser goes back to the client: with a
/// code, or with the news.
#[debug_handler]
async fn decide(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    session: Option<Extension<sessions::Model>>,
    remote: RemoteIP,
    RawQuery(query): RawQuery,
    axum_extra::extract::Form(answer): axum_extra::extract::Form<Answer>,
) -> Result<Response> {
    // The owner answers what the consent page showed, which is what m8r kept.
    let asked = match asked(&ctx, None, query.as_deref()).await? {
        Ok(asked) => asked,
        Err(stop) => return stopped(&v, &ctx, &caller, stop).await,
    };
    let approved = match answer.decision.as_str() {
        "approve" => {
            let approval = Approval {
                client: &asked.client,
                requested: asked.scope.as_deref(),
                granted: &answer.scope,
                resource: &asked.resource,
                redirect_uri: &asked.redirect_uri,
                code_challenge: &asked.code_challenge,
            };
            connections::Model::approve(&ctx.db, &approval).await?
        }
        "deny" => {
            let answer = [
                ("error", "access_denied"),
                ("error_description", "The owner denied the request."),
            ];
            return Ok(redirect(&asked.back(&answer)));
        }
        _ => Err("Choose Approve or Deny.".to_string()),
    };
    match approved {
        Ok(code) => {
            let from = access::address(remote);
            let by = caller.who(session.as_ref().map(|session| &session.0));
            let oauth_client_id = asked.client.id;
            tracing::info!(%from, by, oauth_client_id, "A connection was made");
            Ok(redirect(&asked.back(&[("code", &code)])))
        }
        Err(problem) => consent(&v, &ctx, &caller, &asked, Some(problem)).await,
    }
}

pub fn routes() -> Routes {
    let limit = DefaultBodyLimit::max(BODY_LIMIT);
    Routes::new()
        .add(
            "/.well-known/oauth-protected-resource",
            get(protected_resource),
        )
        // The same, at the address that the MCP endpoint's own path gives it (RFC 9728).
        .add(
            "/.well-known/oauth-protected-resource/mcp",
            get(protected_resource),
        )
        .add(
            "/.well-known/oauth-authorization-server",
            get(authorization_server),
        )
        .add("/oauth/authorize", get(authorize).post(decide))
        .add("/oauth/token", post(token).layer(limit))
}
