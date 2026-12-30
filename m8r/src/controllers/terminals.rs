#![allow(clippy::missing_errors_doc)]
use std::sync::LazyLock;

use axum::{
    http::{header, HeaderValue, StatusCode},
    Extension,
};
use loco_rs::prelude::*;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::repos;
use crate::{
    initializers::access::{self, Caller},
    models::{
        repos::{clone_by_hand, Model as Repo, Params, CLONES_ITSELF},
        sessions,
    },
    settings::Settings,
    terminals::{self, Terminal, Terminals},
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

/// The list, with what's wrong, if something is. `gone`: the caller asked for a terminal
/// that m8r doesn't have, and the list says so.
async fn list(
    v: &TeraView,
    ctx: &AppContext,
    caller: &Caller,
    problem: Option<String>,
    gone: bool,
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
        "gone": gone,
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
    list(&v, &ctx, &caller, None, false).await
}

/// The log's line for a terminal that a caller opened, whatever it runs.
pub(crate) fn log_opened(
    terminal: &Terminal,
    caller: &Caller,
    session: Option<&Extension<sessions::Model>>,
    remote: RemoteIP,
) {
    let from = access::address(remote);
    let by = caller.who(session.map(|session| &session.0));
    let terminal_id = &terminal.id;
    tracing::info!(%from, by, terminal_id, "A terminal was opened");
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
            log_opened(&terminal, &caller, session.as_ref(), remote);
            format::redirect(&terminal.path())
        }
        Err(problem) => list(&v, &ctx, &caller, Some(problem), false).await,
    }
}

/// Which repo a clone is for.
#[derive(Debug, Default, Deserialize)]
pub struct CloneOf {
    /// A repo that m8r has, whose clone isn't there. None: a new repo.
    pub repo_id: Option<i64>,
}

/// Clone a repo in a new terminal, where a person reads what git says and answers what it
/// asks. When git says that the clone went well, m8r saves the repo with what the form
/// said: the one that `repo_id` names, or a new one. The Repos page asks for this, and it's
/// here because it opens a terminal: only who covers the terminals gets one.
#[debug_handler]
pub async fn clone(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    session: Option<Extension<sessions::Model>>,
    remote: RemoteIP,
    Query(of): Query<CloneOf>,
    Form(params): Form<Params>,
) -> Result<Response> {
    let settings = Settings::from_context(&ctx)?;
    let repo = match of.repo_id {
        Some(id) => Some(Repo::find(&ctx.db, id).await?),
        None => None,
    };
    let line = if settings.managed {
        params.clone_line(&ctx.db, of.repo_id).await?
    } else {
        Err(
            "m8r clones only where it manages its account (M8R_MANAGED). Here, clone the \
             repo yourself, and add it by its path."
                .to_string(),
        )
    };
    // m8r clones by itself too, and it must know that this clone is in progress: the
    // terminal holds the clones' lock for as long as it takes.
    let held = match line {
        Ok(line) => match clone_by_hand(&settings)? {
            Some(held) => Ok((line, held)),
            None => Err(CLONES_ITSELF.to_string()),
        },
        Err(problem) => Err(problem),
    };
    let name = format!("Clone {}", params.path.trim());
    let opened = match held {
        Ok(((line, dir), held)) => {
            terminals::open(&ctx, &name, &line)?.map(|terminal| (terminal, dir, held))
        }
        Err(problem) => Err(problem),
    };
    let (terminal, dir, held) = match opened {
        Ok(opened) => opened,
        Err(problem) => return repos::page(&v, &ctx, &caller, &params, Some(problem)).await,
    };
    log_opened(&terminal, &caller, session.as_ref(), remote);
    let path = terminal.path();
    let db = ctx.db.clone();
    // A task of the pages' process, as the terminal is: both end with it.
    tokio::spawn(async move {
        // Until the clone is over and its repo is saved.
        let _held = held;
        // git can leave a directory behind when it fails, and that's no clone to save.
        if terminal.exit_status().await != Some(0) {
            return;
        }
        match Repo::cloned(&db, &settings, &params, repo.as_ref(), &dir).await {
            Ok(Ok(_)) => {}
            Ok(Err(problem)) => tracing::error!(problem, "m8r couldn't save a repo that it cloned"),
            Err(err) => tracing::error!(error = %err, "m8r couldn't save a repo that it cloned"),
        }
    });
    format::redirect(&path)
}

/// One terminal. The page's script attaches to it (see `api::terminals::socket`).
///
/// With no such terminal, the answer is the list, which says that the terminal is gone.
/// Its status is 404: a terminal's page asks for its own address to learn whether m8r still
/// has its terminal.
#[debug_handler]
pub async fn show(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
) -> Result<Response> {
    let Some(terminal) = Terminals::of(&ctx)?.find(&id) else {
        let mut gone = list(&v, &ctx, &caller, None, true).await?;
        *gone.status_mut() = StatusCode::NOT_FOUND;
        return Ok(gone);
    };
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
        .add("/clone", post(clone))
        .add("/{id}", get(show))
        .add("/{id}/close", post(close))
}
