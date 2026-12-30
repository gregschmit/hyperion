#![allow(clippy::missing_errors_doc)]
use axum::Extension;
use loco_rs::prelude::*;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    dotfiles::{self, Account},
    initializers::access::Caller,
    models::{
        repos, runs, settings as record,
        tasks::{self, Items, Params},
        watchlist_items::Action,
    },
    prompts,
    settings::Settings,
    views,
};

/// What a task's form sends. A repo's checkbox sends `repos` once, so a form can send it
/// several times, and its number is text. The box for `enabled` sends it only when it's
/// checked.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Sent {
    name: String,
    category: String,
    action: Option<String>,
    max_items: String,
    repos: Vec<String>,
    schedule: String,
    enabled: bool,
    command: String,
    prompt: String,
}

impl Sent {
    /// What was sent, as a task takes it, and what's wrong with the number, if it isn't
    /// one.
    fn params(self) -> (Params, Option<String>) {
        let max_items = match self.max_items.trim() {
            "" => Ok(0),
            text => text.parse(),
        };
        let problem = max_items
            .is_err()
            .then(|| "Max items is a whole number: 0 for all of them.".to_string());
        let params = Params {
            name: self.name,
            category: self.category,
            action: self.action.unwrap_or_else(|| "all".to_string()),
            max_items: max_items.unwrap_or_default(),
            repos: self.repos.join("\n").as_str().into(),
            schedule: self.schedule.as_str().into(),
            enabled: self.enabled,
            command: self.command,
            prompt: self.prompt,
        };
        (params, problem)
    }
}

/// What "Run" sends from its form. A repo's checkbox sends `repos` once, so a form can send it
/// several times, or not at all.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Asked {
    prompt: String,
    repos: Vec<String>,
}

impl Asked {
    /// What was sent, as a task takes it. The form always chooses: no box checked is no repo,
    /// and not all of them.
    fn params(self) -> runs::Params {
        runs::Params {
            prompt: self.prompt,
            repos: Some(self.repos.join("\n").as_str().into()),
        }
    }
}

/// When each task runs, where, with which command, and with which prompt.
#[debug_handler]
pub async fn index(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
) -> Result<Response> {
    let record = record::Model::get(&ctx.db).await?;
    let tasks = tasks::Model::list(&ctx.db).await?;
    let rows: Vec<_> = tasks.iter().map(views::task).collect();
    // "Run" asks first, in a dialog that's on the page for each task.
    let nothing = runs::Params::default();
    let run_forms: Vec<_> = tasks
        .iter()
        .map(|task| views::run_form(&record, task, &nothing))
        .collect();
    let data = json!({ "tasks": rows, "run_forms": run_forms });
    views::page(&v, &ctx, &caller, "tasks/index.html", "tasks", data).await
}

/// The form for a new task (no `id`) or a saved one, with the prompt compiled as a run would
/// get it now in the first of its repos. A saved one has "Run" too, with what that asks.
async fn form(
    v: &TeraView,
    ctx: &AppContext,
    caller: &Caller,
    id: Option<i64>,
    form: &Params,
    problem: Option<String>,
) -> Result<Response> {
    let record = record::Model::get(&ctx.db).await?;
    let known = repos::Model::list(&ctx.db).await?;
    let chosen: Vec<&repos::Model> = form
        .repos
        .iter()
        .filter_map(|path| known.iter().find(|repo| repo.is_at(&record, path)))
        .collect();
    let repos: Vec<Value> = known
        .iter()
        .map(|repo| {
            let checked = chosen.iter().any(|it| it.id == repo.id);
            json!({ "path": repo.path, "checked": checked })
        })
        .collect();
    let choices: Vec<Value> = Items::CHOICES
        .into_iter()
        .map(|items| {
            let name = match items {
                Items::None => "none",
                _ => items.as_str(),
            };
            let actions = Action::ALL
                .into_iter()
                .filter(|action| items.action(action.as_str()).is_ok())
                .map(Action::as_str)
                .collect::<Vec<_>>()
                .join(",");
            json!({ "value": items.as_str(), "name": name, "actions": actions })
        })
        .collect();
    let variables: Vec<Value> = prompts::VARIABLES
        .into_iter()
        .map(|(name, meaning)| json!({ "name": name, "meaning": meaning }))
        .collect();
    // With the watchlist as it is now, in the first repo that the form names. The variable's
    // own name stands for a run's prompt, so the text shows where one goes.
    let shown = chosen.first().copied();
    let compiled = form.compile(&ctx.db, shown, prompts::RUN_PROMPT).await?;
    // "Run" starts the task as it's saved, whatever the form holds now.
    let saved = match id {
        Some(id) => Some(tasks::Model::find(&ctx.db, id).await?),
        None => None,
    };
    let run_form = saved
        .as_ref()
        .map(|saved| views::run_form(&record, saved, &runs::Params::default()));
    // Of a builtin task, the form changes the schedule and whether it's enabled, and not
    // even those where the dotfiles repo's file says them.
    let task = saved.as_ref().map(|(task, _)| task);
    let builtin = task.is_some_and(|task| task.builtin);
    let says = match task.filter(|task| task.builtin) {
        Some(task) => dotfiles::task_says(&record, &Account::of(ctx)?, &task.name).await,
        None => None,
    };
    let (schedule_from_file, enabled_from_file) = says.unwrap_or_default();
    let data = json!({
        "is_new": id.is_none(),
        "id": id.unwrap_or_default(),
        "builtin": builtin,
        "own": task.is_some_and(tasks::Model::is_own),
        "from_file": says.is_some(),
        "schedule_from_file": schedule_from_file,
        "enabled_from_file": enabled_from_file,
        "form": form,
        "run_form": run_form,
        "repos": repos,
        "choices": choices,
        "actions": Action::ALL.map(Action::as_str),
        "variables": variables,
        "run_prompt": prompts::RUN_PROMPT,
        "compiled_in": shown.map(|repo| repo.path.as_str()).unwrap_or_default(),
        "compiles": compiled.is_ok(),
        "compiled": compiled.unwrap_or_else(|problem| problem),
        "has_problem": problem.is_some(),
        "problem": problem.unwrap_or_default(),
    });
    views::page(v, ctx, caller, "tasks/form.html", "tasks", data).await
}

#[debug_handler]
pub async fn new(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
) -> Result<Response> {
    let agent = Settings::from_context(&ctx)?.agent;
    form(&v, &ctx, &caller, None, &Params::starter(&agent), None).await
}

#[debug_handler]
pub async fn create(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    axum_extra::extract::Form(sent): axum_extra::extract::Form<Sent>,
) -> Result<Response> {
    let (params, problem) = sent.params();
    if problem.is_some() {
        return form(&v, &ctx, &caller, None, &params, problem).await;
    }
    match tasks::Model::create(&ctx.db, &params).await? {
        Ok(_) => format::redirect("/tasks"),
        Err(problem) => form(&v, &ctx, &caller, None, &params, Some(problem)).await,
    }
}

#[debug_handler]
pub async fn edit(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<Response> {
    let task = tasks::Model::find(&ctx.db, id).await?;
    let params = Params::changed(&task, tasks::Changes::default());
    form(&v, &ctx, &caller, Some(id), &params, None).await
}

#[debug_handler]
pub async fn update(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    axum_extra::extract::Form(sent): axum_extra::extract::Form<Sent>,
) -> Result<Response> {
    let listed = tasks::Model::find(&ctx.db, id).await?;
    let (mut params, mut problem) = sent.params();
    if listed.0.builtin {
        // Its form sends the schedule and whether it's enabled, and the rest stays. So
        // does each of the two that the dotfiles repo's file says.
        let record = record::Model::get(&ctx.db).await?;
        let says = dotfiles::task_says(&record, &Account::of(&ctx)?, &listed.0.name).await;
        let (schedule_from_file, enabled_from_file) = says.unwrap_or_default();
        let open = tasks::Changes {
            schedule: (!schedule_from_file).then_some(params.schedule),
            enabled: (!enabled_from_file).then_some(params.enabled),
            ..tasks::Changes::default()
        };
        params = Params::changed(&listed, open);
        problem = None;
    }
    let (task, _) = listed;
    if problem.is_some() {
        return form(&v, &ctx, &caller, Some(id), &params, problem).await;
    }
    match task.revised(&ctx.db, &params).await? {
        Ok(_) => format::redirect(&format!("/tasks/{id}")),
        Err(problem) => form(&v, &ctx, &caller, Some(id), &params, Some(problem)).await,
    }
}

#[debug_handler]
pub async fn remove(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<Response> {
    match tasks::Model::remove(&ctx.db, id).await? {
        Ok(()) => format::redirect("/tasks"),
        // A builtin task stays, and its page says why.
        Err(problem) => {
            let task = tasks::Model::find(&ctx.db, id).await?;
            let params = Params::changed(&task, tasks::Changes::default());
            form(&v, &ctx, &caller, Some(id), &params, Some(problem)).await
        }
    }
}

/// Turn the task on: it runs at its times again.
#[debug_handler]
pub async fn enable(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    tasks::Model::switch(&ctx.db, id, true).await?;
    format::redirect("/tasks")
}

/// Turn the task off: it starts nothing at its times, and its runs that wait are dropped.
#[debug_handler]
pub async fn disable(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    tasks::Model::switch(&ctx.db, id, false).await?;
    format::redirect("/tasks")
}

/// What "Run" asks of task `id`, as a page: `params` hold what was sent, and `problem` says
/// why that queued nothing.
async fn run_form(
    v: &TeraView,
    ctx: &AppContext,
    caller: &Caller,
    id: i64,
    params: &runs::Params,
    problem: Option<String>,
) -> Result<Response> {
    let record = record::Model::get(&ctx.db).await?;
    let task = tasks::Model::find(&ctx.db, id).await?;
    let data = json!({
        "run_form": views::run_form(&record, &task, params),
        "has_problem": problem.is_some(),
        "problem": problem.unwrap_or_default(),
    });
    views::page(v, ctx, caller, "tasks/run.html", "tasks", data).await
}

/// "Run" asks first: for the runs' own prompt, and which of the task's repos they start in.
/// This is its form as a page of its own. The dialog on the tasks' pages is the same form,
/// shown in place.
#[debug_handler]
pub async fn ask(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
) -> Result<Response> {
    run_form(&v, &ctx, &caller, id, &runs::Params::default(), None).await
}

/// Queue the task's runs now: someone asked. The answer goes where the runs are, and that
/// page says that m8r accepted them: the run's own page for one run, and a list of them for
/// several.
#[debug_handler]
pub async fn run(
    ViewEngine(v): ViewEngine<TeraView>,
    State(ctx): State<AppContext>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<i64>,
    axum_extra::extract::Form(asked): axum_extra::extract::Form<Asked>,
) -> Result<Response> {
    let params = asked.params();
    match tasks::Model::run(&ctx.db, id, &params).await? {
        Ok(queued) => match queued.as_slice() {
            [run] => format::redirect(&format!("/runs/{}", run.id)),
            runs => {
                let ids: Vec<_> = runs.iter().map(|run| run.id.to_string()).collect();
                format::redirect(&format!("/runs?id={}", ids.join(",")))
            }
        },
        Err(problem) => run_form(&v, &ctx, &caller, id, &params, Some(problem)).await,
    }
}

pub fn routes() -> Routes {
    Routes::new()
        .prefix("/tasks")
        .add("/", get(index))
        .add("/", post(create))
        .add("/new", get(new))
        .add("/{id}", get(edit))
        .add("/{id}", post(update))
        .add("/{id}/enable", post(enable))
        .add("/{id}/disable", post(disable))
        .add("/{id}/remove", post(remove))
        .add("/{id}/run", get(ask))
        .add("/{id}/run", post(run))
}
