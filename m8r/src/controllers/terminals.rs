#![allow(clippy::missing_errors_doc)]
use std::sync::LazyLock;

use axum::{
    http::{header, HeaderValue},
    Extension,
};
use loco_rs::prelude::*;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{
    initializers::access::{self, Caller},
    models::sessions,
    terminals::{self, Terminals},
    views,
};

/// What the pages call a terminal that's the login shell itself.
const LOGIN_SHELL: &str = "login shell";

/// What a terminal's page may do: run m8r's own scripts and no other site's, send its forms
/// to m8r, and show in no other page's frame, which could take what you type there.
const POLICY: &str = "script-src 'self' 'unsafe-inline'; object-src 'none'; base-uri 'none'; \
                      form-action 'self'; frame-ancestors 'none'";

/// The versions of the xterm.js files in `assets/static/vendor/xterm` (see the README
/// there). A page asks for each file at an address that has its version, so a browser never
/// uses an old one for a new page.
pub const XTERM: &str = "6.0.0";
pub const XTERM_FIT: &str = "0.11.0";

/// The page's own script, at an address that changes when the script does.
static SCRIPT: LazyLock<String> = LazyLock::new(|| {
    let script = include_str!("../../assets/static/terminals.js");
    let digest = format!("{:x}", Sha256::digest(script.as_bytes()));
    format!("/static/terminals.js?v={}", &digest[..8])
});

/// A page of the terminals, under `POLICY`.
async fn page(
    v: &TeraView,
    ctx: &AppContext,
    caller: &Caller,
    key: &str,
    data: serde_json::Value,
) -> Result<Response> {
    let mut page = views::page(v, ctx, caller, key, "terminals", data).await?;
    let policy = HeaderValue::from_static(POLICY);
    page.headers_mut()
        .insert(header::CONTENT_SECURITY_POLICY, policy);
    Ok(page)
}

/// The list, with what's wrong, if something is.
async fn list(
    v: &TeraView,
    ctx: &AppContext,
    caller: &Caller,
    problem: Option<String>,
) -> Result<Response> {
    let terminals = Terminals::of(ctx)?;
    let rows: Vec<_> = terminals
        .list()
        .iter()
        .map(|terminal| views::terminal(terminal))
        .collect();
    let data = json!({
        "terminals": rows,
        "max": terminals::MAX,
        "full": terminals.full(),
        "has_problem": problem.is_some(),
        "problem": problem.unwrap_or_default(),
    });
    page(v, ctx, caller, "terminals/index.html", data).await
}

/// The terminals that m8r keeps.
#[debug_handler]
pub async fn index(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
) -> Result<Response> {
    list(&v, &ctx, &caller, None).await
}

/// Open a terminal: the login shell.
#[debug_handler]
pub async fn open(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    session: Option<Extension<sessions::Model>>,
    remote: RemoteIP,
) -> Result<Response> {
    match terminals::open(&ctx, LOGIN_SHELL, "")? {
        Ok(terminal) => {
            let from = access::address(remote);
            let by = caller.who(session.as_ref().map(|session| &session.0));
            let terminal_id = &terminal.id;
            tracing::info!(%from, by, terminal_id, "A terminal was opened");
            format::redirect(&terminal.path())
        }
        Err(problem) => list(&v, &ctx, &caller, Some(problem)).await,
    }
}

/// One terminal. The page's script attaches to it (see `api::terminals::socket`).
#[debug_handler]
pub async fn show(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
) -> Result<Response> {
    let terminal = Terminals::of(&ctx)?.find(&id).ok_or(Error::NotFound)?;
    let data = json!({
        "terminal": views::terminal(&terminal),
        "xterm_css": format!("/static/vendor/xterm/xterm.css?v={XTERM}"),
        "xterm_js": format!("/static/vendor/xterm/xterm.js?v={XTERM}"),
        "fit_js": format!("/static/vendor/xterm/addon-fit.js?v={XTERM_FIT}"),
        "script": *SCRIPT,
    });
    page(&v, &ctx, &caller, "terminals/show.html", data).await
}

/// Close a terminal. One that's gone already is closed too.
#[debug_handler]
pub async fn close(
    State(ctx): State<AppContext>,
    Path(id): Path<String>,
    Extension(caller): Extension<Caller>,
    session: Option<Extension<sessions::Model>>,
    remote: RemoteIP,
) -> Result<Response> {
    if Terminals::of(&ctx)?.close(&id).await {
        let from = access::address(remote);
        let by = caller.who(session.as_ref().map(|session| &session.0));
        tracing::info!(%from, by, terminal_id = id, "A terminal was closed");
    }
    format::redirect("/terminals")
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/terminals")
        .add("/", get(index))
        .add("/", post(open))
        .add("/{id}", get(show))
        .add("/{id}/close", post(close))
}
