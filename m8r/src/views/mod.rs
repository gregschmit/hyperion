//! What the pages show. The templates are in `assets/views`.

pub mod api;
pub mod markdown;

use std::{sync::LazyLock, time::Duration};

use chrono::{DateTime, FixedOffset, Local};
use loco_rs::prelude::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::{
    dotfiles,
    initializers::access::Caller,
    models::{
        agent_session_turns, agent_sessions, agent_task_runs, agent_tasks, agents, artifacts,
        errors, git_items, repos,
        settings::{self as record, Managed},
    },
    restart::Pending,
    settings::Settings,
    terminals,
};

/// The scheduler ticks every minute. After this long with no tick, it isn't running.
const TICK_LATE: Duration = Duration::from_secs(150);

/// How much of a run's prompt a list gets: the page cuts it to what its column has room for.
const PROMPT_LINE: usize = 160;

/// A tick starts a run within a minute. One that waited this long waited for other runs to
/// end, so the list says when it was created too.
const LONG_WAIT: chrono::Duration = chrono::Duration::minutes(2);

/// The tabs under Settings, in their order: each one's name, and where its page is.
const SETTINGS_TABS: [(&str, &str); 4] = [
    ("Settings", "/settings"),
    ("Tools", "/tools"),
    ("Passkeys", "/passkeys"),
    ("Connections", "/connections"),
];

/// The stylesheet, for a page that carries its own styles.
const STYLES: &str = include_str!("../../assets/static/m8r.css");

/// The stylesheet's address, which changes when the stylesheet does. A browser keeps what it
/// got from an address for a while, and a page needs the styles that it was written with.
static STYLESHEET: LazyLock<String> = LazyLock::new(|| {
    let digest = format!("{:x}", Sha256::digest(STYLES.as_bytes()));
    format!("/static/m8r.css?v={}", &digest[..8])
});

/// The address of the script for voice, which changes when the script does.
static VOICE_SCRIPT: LazyLock<String> = LazyLock::new(|| {
    let script = include_str!("../../assets/static/voice.js");
    let digest = format!("{:x}", Sha256::digest(script.as_bytes()));
    format!("/static/voice.js?v={}", &digest[..8])
});

/// What `base.html` puts in a page's head for the brand: its colors, for the browser's own
/// parts, and its icons and manifest. A page that stands alone gets the same files as text,
/// so they hold plain HTML and nothing for the template engine.
const COLORS: &str = include_str!("../../assets/views/brand/colors.html");
const LINKS: &str = include_str!("../../assets/views/brand/links.html");

/// The logo, on a page that stands alone. Four times the 38 pixels that it's drawn in, so
/// each pixel of the drawing is a whole number of pixels on the page.
const LOGO: &str = "<h1><picture>\
    <source srcset=\"/static/brand/m8r-logo-dark.svg\" media=\"(prefers-color-scheme: dark)\">\
    <img src=\"/static/brand/m8r-logo-light.svg\" alt=\"m8r\" width=\"152\" height=\"168\">\
    </picture></h1>";

/// The styles of a page that stands alone, which come after the palette: one narrow column,
/// and what the sign-in page shows.
const ALONE: &str = "\
body { max-width: 34rem; margin: 4rem auto; padding: 0 1rem; color: var(--text); \
background: var(--page); font-family: system-ui, sans-serif; line-height: 1.5; }
h1 { margin: 0 0 1.5rem; }
h1 img { display: block; }
a { color: var(--link); }
pre { padding: 0.75rem; overflow-x: auto; font: 13px/1.45 ui-monospace, monospace; \
background: var(--panel); border: 1px solid var(--line); border-radius: 6px; }
button { padding: 0.55rem 1rem; font: inherit; color: var(--on-accent); \
background: var(--accent); border: 1px solid var(--link); border-radius: 5px; cursor: pointer; }
button:disabled { opacity: 0.6; cursor: default; }
#sign-in-code { margin: 2rem 0 1rem; padding-top: 1.5rem; border-top: 1px solid var(--line); }
label { display: block; margin-bottom: 0.5rem; }
input { width: 11rem; max-width: 100%; margin: 0 0.5rem 0.5rem 0; padding: 0.55rem 0.6rem; \
font: 16px ui-monospace, monospace; color: var(--text); background: var(--field); \
border: 1px solid var(--line); border-radius: 5px; }
::placeholder { color: var(--muted); opacity: 1; }
#sign-in-code button { color: var(--text); background: var(--panel); border-color: var(--line); }
";

/// The stylesheet's palette: its `:root` rule, which names each color.
fn palette() -> &'static str {
    let rule = STYLES.find(":root {").map_or("", |at| &STYLES[at..]);
    rule.find('}').map_or(rule, |end| &rule[..=end])
}

/// A page that stands alone, with the brand's logo and then `body`, which is HTML. Its styles
/// are in it, with the stylesheet's palette: whoever gets this page may have no session, and
/// so can't get the stylesheet. The guard's refusals are such pages. So is the page for a
/// static file that isn't there, `assets/static/404.html`: a test keeps that file the same
/// as what this makes.
#[must_use]
pub fn alone(body: &str) -> String {
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>m8r</title>\n{COLORS}{LINKS}<style>\n{palette}\n{ALONE}</style>\n</head>\n\
         <body>\n{LOGO}\n{body}\n</body>\n</html>\n",
        palette = palette(),
    )
}

/// A time as the pages show it: in the server's time zone.
#[must_use]
pub fn time(at: &DateTimeWithTimeZone) -> String {
    at.with_timezone(&Local)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

fn time_or_blank(at: Option<&DateTimeWithTimeZone>) -> String {
    at.map(time).unwrap_or_default()
}

/// How long something took, in words: "45 s", "14 min", "1 h 5 min".
#[must_use]
pub fn duration(took: chrono::Duration) -> String {
    let seconds = took.num_seconds().max(0);
    match (seconds / 3600, seconds % 3600 / 60) {
        (0, 0) => format!("{seconds} s"),
        (0, minutes) => format!("{minutes} min"),
        (hours, 0) => format!("{hours} h"),
        (hours, minutes) => format!("{hours} h {minutes} min"),
    }
}

/// A run's three times, as one cell of the list has room for them.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RunTimes {
    /// When it ran: "2026-11-23 09:00 – 09:14". The day shows once, unless the run ended on
    /// another day. Until it has run, the last thing that's known of it: "started at …",
    /// "created at …".
    pub times: String,
    /// How long its command ran: "14 min". Blank until it ends.
    pub duration: String,
    /// When it was created, if it then waited long (see `LONG_WAIT`). Blank if not.
    pub waited_since: String,
}

/// A run's times for the list, as the clocks of `created`, `started` and `finished` read.
#[must_use]
pub fn run_times(
    created: DateTime<FixedOffset>,
    started: Option<DateTime<FixedOffset>>,
    finished: Option<DateTime<FixedOffset>>,
) -> RunTimes {
    let whole = |at: DateTime<FixedOffset>| at.format("%Y-%m-%d %H:%M").to_string();
    // `at`, with its day only if that isn't the day of `shown`, which the reader has.
    let after = |shown: DateTime<FixedOffset>, at: DateTime<FixedOffset>| {
        if at.date_naive() == shown.date_naive() {
            return at.format("%H:%M").to_string();
        }
        whole(at)
    };
    let (times, took) = match (started, finished) {
        (Some(started), Some(finished)) => (
            format!("{} – {}", whole(started), after(started, finished)),
            Some(finished - started),
        ),
        (Some(started), None) => (format!("started at {}", whole(started)), None),
        // It failed before it could start.
        (None, Some(finished)) => (format!("finished at {}", whole(finished)), None),
        (None, None) => (format!("created at {}", whole(created)), None),
    };
    let waited_since = started
        .or(finished)
        .filter(|first| *first - created >= LONG_WAIT)
        .map(|first| after(first, created));
    RunTimes {
        times,
        duration: took.map(duration).unwrap_or_default(),
        waited_since: waited_since.unwrap_or_default(),
    }
}

/// What m8r sees whenever someone looks at a page: whether the scheduler ticks, and whether
/// m8r is set up. Each raises its error or clears it, so the page shows what's true now.
///
/// # Errors
/// When a query fails.
pub async fn look(ctx: &AppContext) -> Result<()> {
    let last_tick = std::fs::metadata(Settings::from_context(ctx)?.tick_file())
        .and_then(|file| file.modified())
        .ok();
    // A scheduler that's down can't say so. So a page raises its error, and the next tick
    // clears it.
    if last_tick.is_none_or(|at| at.elapsed().is_ok_and(|age| age > TICK_LATE)) {
        let since = last_tick.map_or_else(
            || "yet".to_string(),
            |at| {
                let at = DateTime::<Local>::from(at).format("%Y-%m-%d %H:%M");
                format!("since {at}")
            },
        );
        let message = format!(
            "The scheduler isn't running, so nothing starts a run: it ticks every minute, and \
             there was no tick {since}."
        );
        errors::Model::raise(&ctx.db, errors::SCHEDULER, &message, None).await?;
    }
    Ok(errors::Model::check_setup(&ctx.db).await?)
}

/// Render a page. Every page also shows the errors that are open, so `data` gets them, for a
/// caller who covers the errors: they tell of every part of m8r.
///
/// # Errors
/// When a query or the template fails.
pub async fn page(
    v: &TeraView,
    ctx: &AppContext,
    caller: &Caller,
    key: &str,
    section: &str,
    mut data: Value,
) -> Result<Response> {
    look(ctx).await?;
    let open: Vec<Value> = if caller.covers(errors::RESOURCE) {
        let open = errors::Model::open(&ctx.db).await?;
        open.iter().map(error).collect()
    } else {
        Vec::new()
    };
    data["shared"] = json!(false);
    data["stylesheet"] = json!(*STYLESHEET);
    data["voice_script"] = json!(*VOICE_SCRIPT);
    data["section"] = json!(section);
    data["error_count"] = json!(open.len());
    data["open_errors"] = json!(open);
    format::render().view(v, key, data)
}

/// Render a page that's a tab under Settings: `page`, with the row of tabs for
/// `settings/tabs.html`. `href` says which tab the page is.
///
/// # Errors
/// When a query or the template fails.
pub async fn settings_page(
    v: &TeraView,
    ctx: &AppContext,
    caller: &Caller,
    key: &str,
    href: &str,
    mut data: Value,
) -> Result<Response> {
    let tabs: Vec<Value> = SETTINGS_TABS
        .iter()
        .map(|(name, at)| json!({ "name": name, "href": at, "current": *at == href }))
        .collect();
    data["tabs"] = json!(tabs);
    page(v, ctx, caller, key, "settings", data).await
}

/// Render a page for a guest, who holds a share link and no session. The page is all that
/// the link is for: it has no way to the other pages, and none of m8r's errors. Its styles
/// are in it, since the stylesheet needs a session too.
///
/// # Errors
/// When the template fails.
pub fn guest_page(v: &TeraView, key: &str, mut data: Value) -> Result<Response> {
    data["shared"] = json!(true);
    data["styles"] = json!(STYLES);
    data["error_count"] = json!(0);
    format::render().view(v, key, data)
}

#[must_use]
pub fn error(error: &errors::Model) -> Value {
    // Where the error can be looked into, or put right.
    let href = match error.subject.as_str() {
        errors::TASKS => "/agent_tasks/new".to_string(),
        errors::ACCOUNT => "/settings".to_string(),
        errors::DOTFILES | errors::FILE => "/tools".to_string(),
        errors::INSTALL | errors::UPDATE | errors::AUTH => "/tools".to_string(),
        subject if subject.starts_with("repo ") => "/repos".to_string(),
        subject if subject.starts_with("passkey ") => "/passkeys".to_string(),
        _ => error
            .agent_task_run_id
            .map(|id| format!("/agent_task_runs/{id}"))
            .unwrap_or_default(),
    };
    json!({
        "subject": error.subject,
        "message": error.message,
        // The alert has room for a line.
        "summary": error.message.lines().next().unwrap_or_default(),
        "href": href,
        "created_at": time(&error.created_at),
        "open": error.cleared_at.is_none(),
        "cleared_at": time_or_blank(error.cleared_at.as_ref()),
    })
}

#[must_use]
pub fn run(run: &agent_task_runs::Model) -> Value {
    // On the server's clock, like every time on the pages.
    let local = |at: &DateTimeWithTimeZone| at.with_timezone(&Local).fixed_offset();
    let at = run_times(
        local(&run.created_at),
        run.started_at.as_ref().map(local),
        run.finished_at.as_ref().map(local),
    );
    json!({
        "id": run.id,
        "agent_task_id": run.agent_task_id,
        "name": run.name,
        "repo": run.repo,
        "command": run.command,
        "status": run.status,
        "created_at": time(&run.created_at),
        "started_at": time_or_blank(run.started_at.as_ref()),
        "finished_at": time_or_blank(run.finished_at.as_ref()),
        // The three of them for the list, which has one cell for them.
        "times": at.times,
        "duration": at.duration,
        "waited_since": at.waited_since,
        "prompt": run.prompt,
        // The list has room for the start of a line of it.
        "prompt_line": prompt_line(&run.prompt),
        "input": run.input,
        "output": run.output,
        "error": run.error,
    })
}

/// The start of a prompt's first line, for a list.
fn prompt_line(prompt: &str) -> String {
    let line = prompt.lines().next().unwrap_or_default();
    line.chars().take(PROMPT_LINE).collect()
}

/// The settings record, for its page: all of it but the private key. Where m8r manages its
/// account, also the name that the account has now. The record's `username` is the one
/// that it has after the next start.
///
/// `url` is where people reach m8r now (`settings.url`), and `restart` says whether a change
/// of the record waits for a restart.
#[must_use]
pub fn settings(
    record: &record::Model,
    managed: Option<&Managed>,
    url: &str,
    restart: Pending,
) -> Value {
    let url = url.trim_end_matches('/');
    let memory_max = managed.and_then(Managed::memory_max);
    json!({
        "username": record.username,
        "dotfiles_repo": record.dotfiles_repo,
        "repos_dir": record.repos_dir,
        "ssh_public_key": record.ssh_public_key,
        "fqdn": record.fqdn,
        "memory_limit_gb": record.memory_limit_gb,
        "managed": managed.is_some(),
        "username_now": managed.map(|managed| managed.username.as_str()),
        "url": url,
        // The page shows the address in force only where the record's name isn't it.
        "url_differs": !url.eq_ignore_ascii_case(&format!("https://{}", record.fqdn)),
        "memory_max": memory_max.map(gb),
        "memory_is_set": memory_max.is_some_and(record::memory_is_set),
        "waits": restart == Pending::Waits,
    })
}

/// So many bytes of memory in GB of 1024³, with a tenth where it isn't whole: `10 GB`, or
/// `9.8 GB`.
#[must_use]
pub fn gb(bytes: u64) -> String {
    const GB: u128 = 1024 * 1024 * 1024;
    let tenths = (u128::from(bytes) * 10 + GB / 2) / GB;
    match tenths % 10 {
        0 => format!("{} GB", tenths / 10),
        tenth => format!("{}.{tenth} GB", tenths / 10),
    }
}

/// A repo, and how many git items and tasks it has.
#[must_use]
pub fn repo(repo: &repos::Model, (items, tasks): (u64, u64), record: &record::Model) -> Value {
    json!({
        "id": repo.id,
        "path": repo.path,
        "url": repo.url,
        // Its clone isn't there, so "Clone" can make it.
        "missing": !repo.dir(record).is_dir(),
        "items": items,
        "tasks": tasks,
    })
}

/// The dotfiles repo as the Tools page shows it: where it's from, its checkout, and what
/// its file says. Each of the file's keys has its own name here.
#[must_use]
pub fn dotfiles(state: &dotfiles::State) -> Value {
    let file = state.file.as_ref().and_then(|file| file.as_ref().ok());
    let unusable = state.file.as_ref().and_then(|file| file.as_ref().err());
    let text = |value: Option<&String>| value.cloned().unwrap_or_default();
    json!({
        "dotfiles_repo": state.source,
        "dir": state.dir.as_ref().ok().map(|dir| dir.display().to_string()),
        "problem": state.dir.as_ref().err().or(unusable),
        "cloned": state.cloned,
        "commit": state.commit,
        // Whether m8r can use the file.
        "file": file.is_some(),
        "repos_dir": file.map(|file| file.repos_dir.as_str()),
        "install": text(file.and_then(|file| file.install.as_ref())),
        "update": text(file.and_then(|file| file.update.as_ref())),
        "auth": text(file.and_then(|file| file.auth.as_ref())),
        "auth_check": text(file.and_then(|file| file.auth_check.as_ref())),
        "tools": file.map_or_else(Vec::new, |file| file.tools.clone()),
    })
}

/// The last check of the sign-ins as the Tools page shows it.
#[must_use]
pub fn auth_check(check: &dotfiles::Check) -> Value {
    let at = DateTime::<Local>::from(check.at).fixed_offset();
    json!({
        "passed": check.passed(),
        // None: the command gave no answer.
        "code": check.code,
        "said": check.said,
        "checked_at": time(&at),
    })
}

/// A terminal: whether it's `running` or has `ended`, and then how.
#[must_use]
pub fn terminal(terminal: &terminals::Terminal) -> Value {
    let ended = terminal.ended();
    let end = match ended {
        None => String::new(),
        Some(Some(exit_status)) => format!("exit status {exit_status}"),
        Some(None) => "a signal killed it".to_string(),
    };
    json!({
        "id": terminal.id,
        "name": terminal.name,
        "command": terminal.command,
        "created_at": time(&terminal.created_at),
        "status": if ended.is_some() { "ended" } else { "running" },
        "end": end,
    })
}

/// A git item. Its URL names its repo's project, so the page shows no repo beside it.
#[must_use]
pub fn git_item((item, _): &git_items::Listed) -> Value {
    let category = git_items::Category::parse(&item.category);
    json!({
        "id": item.id,
        "url": item.url,
        "label": item.label(),
        "title": item.title,
        "category": item.category,
        "priority": item.priority,
        "note": item.note,
        "action": item.action,
        "actions": git_items::Action::choices(category).collect::<Vec<_>>(),
        "checked_at": time_or_blank(item.checked_at.as_ref()),
    })
}

/// An agent in the list. `tasks` are the names of the tasks that it's the agent of.
#[must_use]
pub fn agent(agent: &agents::Model, tasks: &[&str]) -> Value {
    json!({
        "id": agent.id,
        "name": agent.name,
        "tool": agent.tool,
        "model": agent.model,
        "effort": agent.effort,
        "default": agent.default,
        "tasks": tasks,
    })
}

/// What the box that starts a session needs: the agent's id, or none for the default one,
/// what the box calls the agent, the repos to choose from (none: the box doesn't ask), and
/// how many lines the box has.
#[must_use]
pub fn start(agent_id: Option<i64>, agent: &str, repos: Vec<Value>, rows: u8) -> Value {
    json!({
        "agent_id": agent_id,
        "agent": agent,
        "repos": repos,
        "rows": rows,
        "prompt": "",
        "autofocus": true,
    })
}

/// A session in a list: its name, where it works, and where its last turn is. `repos` are
/// the ones that m8r has.
#[must_use]
pub fn session((session, last): &agent_sessions::Listed, repos: &[repos::Model]) -> Value {
    let repo = repos.iter().find(|repo| Some(repo.id) == session.repo_id);
    json!({
        "id": session.id,
        "name": session.name,
        "tool": session.tool,
        "repo": repo.map(|repo| repo.path.as_str()).unwrap_or_default(),
        "status": last.as_ref().map(|turn| turn.status.as_str()).unwrap_or_default(),
        "created_at": time(&session.created_at),
        "updated_at": time(&session.updated_at),
    })
}

/// A turn on its session's page: the prompt, and the answer as markdown.
#[must_use]
pub fn turn(turn: &agent_session_turns::Model) -> Value {
    let took = turn.finished_at.map(|at| duration(at - turn.created_at));
    json!({
        "id": turn.id,
        "status": turn.status,
        "live": !turn.is_over(),
        "prompt": turn.prompt,
        "command": turn.command,
        "input": turn.input,
        "output": turn.output,
        "output_html": markdown::render(&turn.output),
        "error": turn.error,
        "created_at": time(&turn.created_at),
        "duration": took.unwrap_or_default(),
    })
}

/// A task in the list, with its agent's name from `agents`.
#[must_use]
pub fn task((task, repos): &agent_tasks::Listed, agents: &[agents::Model]) -> Value {
    let agent = agents.iter().find(|agent| agent.id == task.agent_id);
    let mut schedule = Vec::new();
    let mut unreadable = false;
    for text in task.times() {
        let time = agent_tasks::parse(text).ok();
        // A valid time can have no cron equivalent. Cron also omits the time zone.
        unreadable |= time.is_none();
        schedule.push(json!({
            "text": text,
            "cron": time.as_ref().and_then(|t| t.to_cron().ok()),
            "zone": time.as_ref().and_then(hron::Schedule::timezone),
        }));
    }
    // On the server's clock, like every time on the pages.
    let next = task
        .next(&jiff::Zoned::now())
        .map(|at| at.strftime("%a %Y-%m-%d %H:%M").to_string())
        .unwrap_or_default();
    json!({
        "id": task.id,
        "name": task.name,
        "category": task.category,
        "action": task.action,
        "max_items": task.max_items,
        "repos": repos.iter().map(|repo| repo.path.as_str()).collect::<Vec<_>>(),
        "schedule": schedule,
        "enabled": task.enabled,
        "agent_id": task.agent_id,
        "agent": agent.map(|agent| agent.name.as_str()).unwrap_or_default(),
        // The first of its times to come. Blank while it's off, and with no times.
        "next": next,
        "unreadable": unreadable,
    })
}

/// What "Run" asks before it queues a task's runs: the runs' own prompt, and which of the
/// task's repos they start in. `params` hold what was sent. At first that's nothing: no
/// prompt, and every repo. The settings `record` says where a path's clone is.
#[must_use]
pub fn run_form(
    record: &record::Model,
    (task, repos): &agent_tasks::Listed,
    params: &agent_task_runs::Params,
) -> Value {
    let repos: Vec<Value> = repos
        .iter()
        .map(|repo| json!({ "path": repo.path, "checked": params.chooses(record, repo) }))
        .collect();
    json!({
        "id": task.id,
        "name": task.name,
        "prompt": params.prompt,
        "repos": repos,
    })
}

/// The cards on a dashboard or a run. Only the sandboxed frame gets the HTML.
///
/// # Errors
/// When the query fails.
pub async fn artifacts(
    db: &DatabaseConnection,
    owner: artifacts::Owner,
    share_token: Option<&str>,
) -> ModelResult<Vec<Value>> {
    let items = artifacts::Model::list(db, owner).await?;
    let parent = owner.path();
    let query = share_token.map_or_else(String::new, |token| format!("?token={token}"));
    Ok(items
        .iter()
        .map(|item| {
            json!({
                "name": item.name,
                "path": format!("{parent}/artifacts/{}{query}", item.id),
                "url": item.url,
                "host": url::Url::parse(&item.url).ok().map(|url| url.authority().to_string()),
                "updated_at": time(&item.updated_at),
            })
        })
        .collect())
}
