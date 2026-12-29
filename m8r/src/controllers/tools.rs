#![allow(clippy::missing_errors_doc)]
use axum::Extension;
use loco_rs::prelude::*;
use serde_json::{json, Value};

use super::terminals::log_opened;
use crate::{
    dotfiles::{self, Account, Command},
    initializers::access::Caller,
    models::{sessions, settings as record, tools::Model},
    terminals, views,
};

/// What the page says when someone asks for what m8r does only for an account of its own.
const NOT_MANAGED: &str = "m8r installs and updates only where it manages its account \
                           (M8R_MANAGED). Here, the account is yours to keep.";

/// The Tools page, with what's wrong, if something is. It shows the tools as they are now:
/// a tool that nobody asked lately is asked first.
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
    let file = state.as_ref().and_then(|state| state.file.as_ref().ok());
    let rows = Model::list(&ctx.db).await?;
    let tools: Vec<Value> = rows
        .iter()
        .map(|row| views::tool(row, file.and_then(|file| file.tool(&row.name))))
        .collect();
    let data = json!({
        "managed": account.settings.managed,
        "dotfiles": state.as_ref().map(views::dotfiles),
        "tools_updated_at": record.tools_updated_at.as_ref().map(views::time),
        "tools": tools,
        "has_problem": problem.is_some(),
        "problem": problem.unwrap_or_default(),
    });
    views::settings_page(v, ctx, caller, "tools/index.html", "/tools", data).await
}

/// The dotfiles repo, and the tools that its `m8r.toml` declares.
#[debug_handler]
pub async fn index(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
) -> Result<Response> {
    page(&v, &ctx, &caller, None).await
}

/// "Update now": open a terminal that runs `m8r task update`, which updates the dotfiles
/// and the tools there, where a person reads and answers.
#[debug_handler]
pub async fn update(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    session: Option<Extension<sessions::Model>>,
    remote: RemoteIP,
) -> Result<Response> {
    let account = Account::of(&ctx)?;
    if !account.settings.managed {
        return page(&v, &ctx, &caller, Some(NOT_MANAGED.to_string())).await;
    }
    if dotfiles::updating(&account.settings) {
        return page(&v, &ctx, &caller, Some(dotfiles::IN_PROGRESS.to_string())).await;
    }
    match terminals::open_own(&ctx, "Update now", &["task", "update"])? {
        Ok(terminal) => {
            log_opened(&terminal, &caller, session.as_ref(), remote);
            format::redirect(&terminal.path())
        }
        Err(problem) => page(&v, &ctx, &caller, Some(problem)).await,
    }
}

/// "Check now": ask each tool how it is.
#[debug_handler]
pub async fn ask(State(ctx): State<AppContext>) -> Result<Response> {
    dotfiles::look(&ctx.db, &Account::of(&ctx)?, true).await?;
    format::redirect("/tools")
}

/// Run one of a tool's commands in a new terminal: its `install`, its `update` or its
/// `login`. When the command ends, m8r asks the tool how it is.
#[debug_handler]
pub async fn run(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    session: Option<Extension<sessions::Model>>,
    remote: RemoteIP,
    Path((name, command)): Path<(String, String)>,
) -> Result<Response> {
    let command = Command::parse(&command).ok_or(Error::NotFound)?;
    let account = Account::of(&ctx)?;
    if !account.settings.managed {
        return page(&v, &ctx, &caller, Some(NOT_MANAGED.to_string())).await;
    }
    // An update runs these commands itself, and two that install one tool at a time is one
    // too many. So an `install` or an `update` holds the update's lock for as long as its
    // terminal takes, and no command starts while something holds it. A `login` changes no
    // tool, and its terminal can wait long for a person, so it holds nothing.
    let Some(lock) = dotfiles::lock(&account.settings)? else {
        return page(&v, &ctx, &caller, Some(dotfiles::IN_PROGRESS.to_string())).await;
    };
    let lock = (command != Command::Login).then_some(lock);
    let record = record::Model::get(&ctx.db).await?;
    let (shell, home) = (&account.settings.shell, &account.home);
    let file = dotfiles::file(&record, shell, home).await;
    let line = file
        .as_ref()
        .and_then(|file| file.tool(&name))
        .and_then(|tool| tool.command(command));
    let Some(line) = line else {
        drop(lock);
        let problem = format!(
            "{} gives the tool {name} no {} command.",
            dotfiles::FILE,
            command.as_str()
        );
        return page(&v, &ctx, &caller, Some(problem)).await;
    };
    // The tool and the button: the terminal shows the command beside its name.
    let title = format!("{name}: {}", command.button());
    let terminal = match terminals::open(&ctx, &title, line)? {
        Ok(terminal) => terminal,
        Err(problem) => {
            drop(lock);
            return page(&v, &ctx, &caller, Some(problem)).await;
        }
    };
    log_opened(&terminal, &caller, session.as_ref(), remote);
    let path = terminal.path();
    let db = ctx.db.clone();
    // A task of the pages' process, as the terminal is: both end with it.
    tokio::spawn(async move {
        let exit_status = terminal.exit_status().await;
        if let Err(err) = dotfiles::ran(&db, &account, &name, command, exit_status).await {
            tracing::error!(error = %err, tool = name, "m8r couldn't ask a tool how it is");
        }
        drop(lock);
    });
    format::redirect(&path)
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/tools")
        .add("/", get(index))
        .add("/update", post(update))
        .add("/check", post(ask))
        .add("/{name}/{command}", post(run))
}
