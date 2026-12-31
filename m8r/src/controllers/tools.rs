#![allow(clippy::missing_errors_doc)]
use axum::Extension;
use loco_rs::prelude::*;
use serde_json::json;

use super::terminals::log_opened;
use crate::{
    dotfiles::{self, Account, Command},
    initializers::access::Caller,
    models::{sessions, settings as record},
    terminals, views,
};

/// What the page says when someone asks for what m8r does only for an account of its own.
const NOT_MANAGED: &str = "m8r runs the commands of the dotfiles repo only where it manages \
                           its account (M8R_MANAGED). Here, the account is yours to keep.";

/// The Tools page, with what's wrong, if something is. It shows the dotfiles repo as it is
/// now: sign-ins that nobody checked lately are checked first.
async fn page(
    v: &TeraView,
    ctx: &AppContext,
    caller: &Caller,
    problem: Option<String>,
) -> Result<Response> {
    let account = Account::of(ctx)?;
    dotfiles::look(&ctx.db, &account, false).await?;
    let record = record::Model::get(&ctx.db).await?;
    let state = dotfiles::State::of(&record, &account).await;
    let check = dotfiles::Check::read(&account.settings);
    let (install_out, update_out) = dotfiles::printed(&account.settings);
    let data = json!({
        "managed": account.settings.managed,
        "dotfiles": state.as_ref().map(views::dotfiles),
        "check": check.as_ref().map(views::auth_check),
        "install_out": install_out,
        "update_out": update_out,
        "has_problem": problem.is_some(),
        "problem": problem.unwrap_or_default(),
    });
    views::settings_page(v, ctx, caller, "tools/index.html", "/tools", data).await
}

/// The dotfiles repo, and what its `m8r.toml` says.
#[debug_handler]
pub async fn index(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
) -> Result<Response> {
    page(&v, &ctx, &caller, None).await
}

/// "Auth check": check the sign-ins now.
#[debug_handler]
pub async fn ask(State(ctx): State<AppContext>) -> Result<Response> {
    dotfiles::look(&ctx.db, &Account::of(&ctx)?, true).await?;
    format::redirect("/tools")
}

/// Run one of the file's commands in a new terminal, where a person reads and answers: its
/// `install`, its `update` or its `auth`. When the command ends, m8r checks the sign-ins.
#[debug_handler]
pub async fn run(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    session: Option<Extension<sessions::Model>>,
    remote: RemoteIP,
    Path(command): Path<String>,
) -> Result<Response> {
    let command = Command::parse(&command).ok_or(Error::NotFound)?;
    let account = Account::of(&ctx)?;
    if !account.settings.managed {
        return page(&v, &ctx, &caller, Some(NOT_MANAGED.to_string())).await;
    }
    let record = record::Model::get(&ctx.db).await?;
    let line = match dotfiles::line(&record, &account, command).await {
        Ok(line) => line,
        Err(problem) => return page(&v, &ctx, &caller, Some(problem)).await,
    };
    let terminal = match terminals::open(&ctx, command.button(), &line)? {
        Ok(terminal) => terminal,
        Err(problem) => return page(&v, &ctx, &caller, Some(problem)).await,
    };
    log_opened(&terminal, &caller, session.as_ref(), remote);
    let path = terminal.path();
    let db = ctx.db.clone();
    // A task of the pages' process, as the terminal is: both end with it.
    tokio::spawn(async move {
        let exit_status = terminal.exit_status().await;
        if let Err(err) = dotfiles::ran(&db, &account, command, exit_status).await {
            let command = command.as_str();
            tracing::error!(error = %err, command, "m8r couldn't look at the dotfiles repo");
        }
    });
    format::redirect(&path)
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/tools")
        .add("/", get(index))
        .add("/check", post(ask))
        .add("/{command}", post(run))
}
