#![allow(clippy::missing_errors_doc)]
use axum::Extension;
use loco_rs::prelude::*;
use serde::Deserialize;
use serde_json::{json, Value};

use super::terminals::log_opened;
use crate::{
    dotfiles::{self, Account, Command},
    initializers::access::Caller,
    models::{sessions, settings as record, tasks, tools::Model, Checked},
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
    // With no dotfiles repo, m8r goes by its own tools.
    let own = match state {
        Some(_) => None,
        None => dotfiles::file(&record, &account).await,
    };
    let file = match &state {
        Some(state) => state.file.as_ref().ok(),
        None => own.as_ref(),
    };
    let rows = Model::list(&ctx.db).await?;
    let tools: Vec<Value> = rows
        .iter()
        .map(|row| views::tool(row, file.and_then(|file| file.tool(&row.name))))
        .collect();
    let builtin = dotfiles::builtin(&account.settings);
    // The task whose run updates the tools: the page says when that is.
    let task = tasks::Model::own(&ctx.db).await?;
    let data = json!({
        "managed": account.settings.managed,
        // Whether an update has something to do here.
        "updates": dotfiles::updates(&record, &account),
        "dotfiles": state.as_ref().map(views::dotfiles),
        "last": views::last_update(&dotfiles::Last::of(&account.settings)),
        "builtin": builtin.iter().map(|tool| tool.name.as_str()).collect::<Vec<_>>(),
        "task": task.map(|task| views::task(&(task, Vec::new()))),
        "tools_updated_at": record.tools_updated_at.as_ref().map(views::time),
        "tools": tools,
        "has_problem": problem.is_some(),
        "problem": problem.unwrap_or_default(),
    });
    views::settings_page(v, ctx, caller, "tools/index.html", "/tools", data).await
}

/// One tool's page: how it is, and all that puts it right, in the order that someone new
/// goes through. A tool's error links here.
async fn tool_page(
    v: &TeraView,
    ctx: &AppContext,
    caller: &Caller,
    name: &str,
    notice: Option<Checked<String>>,
) -> Result<Response> {
    let account = Account::of(ctx)?;
    dotfiles::look(&ctx.db, &account, false).await?;
    let record = record::Model::get(&ctx.db).await?;
    let file = dotfiles::file(&record, &account).await;
    let rows = Model::list(&ctx.db).await?;
    let row = rows.iter().find(|row| row.name == name);
    let row = row.ok_or(Error::NotFound)?;
    let declared = file.as_ref().and_then(|file| file.tool(name));
    let (said, problem) = match notice {
        Some(Ok(said)) => (said, String::new()),
        Some(Err(problem)) => (String::new(), problem),
        None => (String::new(), String::new()),
    };
    let data = json!({
        "managed": account.settings.managed,
        "tool": views::tool(row, declared),
        "updating": dotfiles::updating(&account.settings),
        "said": said,
        "has_problem": !problem.is_empty(),
        "problem": problem,
    });
    views::settings_page(v, ctx, caller, "tools/show.html", "/tools", data).await
}

/// One tool.
#[debug_handler]
pub async fn show(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(name): Path<String>,
) -> Result<Response> {
    tool_page(&v, &ctx, &caller, &name, None).await
}

/// What the token form sends. The token is in the body of a POST: never in an address.
#[derive(Deserialize)]
pub struct Token {
    #[serde(default)]
    host: String,
    #[serde(default)]
    token: String,
}

/// Sign a tool in with a token: its `token` command gets it, and m8r keeps none of it.
#[debug_handler]
pub async fn token(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(name): Path<String>,
    Form(sent): Form<Token>,
) -> Result<Response> {
    let account = Account::of(&ctx)?;
    if !account.settings.managed {
        let notice = Some(Err(NOT_MANAGED.to_string()));
        return tool_page(&v, &ctx, &caller, &name, notice).await;
    }
    let signed_in = dotfiles::sign_in(&ctx.db, &account, &name, &sent.host, &sent.token).await?;
    let notice = signed_in.map(|()| format!("{name} took the token for {}.", sent.host.trim()));
    tool_page(&v, &ctx, &caller, &name, Some(notice)).await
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
    let file = dotfiles::file(&record, &account).await;
    let line = file
        .as_ref()
        .and_then(|file| file.tool(&name))
        .and_then(|tool| tool.command(command));
    let Some(line) = line else {
        drop(lock);
        let problem = format!("The tool {name} has no {} command.", command.as_str());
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
        .add("/{name}", get(show))
        .add("/{name}/token", post(token))
        .add("/{name}/{command}", post(run))
}
