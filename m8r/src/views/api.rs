//! What the API and the MCP tools give back. An entity never goes out as it is.

use loco_rs::prelude::*;
use serde_json::{json, Value};

use crate::{
    models::{repos, runs, settings as record, tasks, watchlist_items},
    restart::Pending,
};

fn time(at: Option<&DateTimeWithTimeZone>) -> Option<String> {
    at.map(DateTimeWithTimeZone::to_rfc3339)
}

#[must_use]
pub fn repo(repo: &repos::Model) -> Value {
    json!({ "id": repo.id, "path": repo.path, "url": repo.url })
}

/// The settings record: all of it but the private key, which never leaves m8r. `restart`
/// says what restart m8r has before it: blank for none, `now` when m8r ends as this answer
/// goes out, and `waits` when a change of the record waits for one.
#[must_use]
pub fn settings(record: &record::Model, restart: Pending) -> Value {
    json!({
        "username": record.username,
        "dotfiles_repo": record.dotfiles_repo,
        "repos_dir": record.repos_dir,
        "ssh_public_key": record.ssh_public_key,
        "fqdn": record.fqdn,
        "memory_limit_gb": record.memory_limit_gb,
        // When the last update of the tools ended. m8r sets it, and nobody else does.
        "tools_updated_at": time(record.tools_updated_at.as_ref()),
        "restart": restart.as_str(),
    })
}

#[must_use]
pub fn watchlist_item((item, repo): &watchlist_items::Listed) -> Value {
    json!({
        "id": item.id,
        "url": item.url,
        "repo_id": repo.id,
        // The repo's path.
        "repo": repo.path,
        "category": item.category,
        "priority": item.priority,
        "note": item.note,
        "action": item.action,
        // The forge's title, once m8r has asked for it.
        "title": item.title,
        "checked_at": time(item.checked_at.as_ref()),
    })
}

#[must_use]
pub fn task((task, repos): &tasks::Listed) -> Value {
    let next = task
        .next(&jiff::Zoned::now())
        .map(|at| at.timestamp().to_string());
    json!({
        "id": task.id,
        "name": task.name,
        "category": task.category,
        "action": task.action,
        "max_items": task.max_items,
        // The paths of the repos' clones.
        "repos": repos.iter().map(|repo| repo.path.as_str()).collect::<Vec<_>>(),
        "schedule": task.times().collect::<Vec<_>>(),
        "enabled": task.enabled,
        // m8r keeps a builtin task by its name: only its schedule, and whether it's enabled,
        // change here.
        "builtin": task.builtin,
        "command": task.command,
        "prompt": task.prompt,
        // The first of its times to come. None while it's off, and with no times.
        "next": next,
    })
}

/// A run in a list: all but what its command got and what it printed, which are long.
#[must_use]
pub fn run(run: &runs::Model) -> Value {
    json!({
        "id": run.id,
        "task_id": run.task_id,
        "name": run.name,
        "repo_id": run.repo_id,
        "repo": run.repo,
        "command": run.command,
        // The run's own. Blank when it has none.
        "prompt": run.prompt,
        "status": run.status,
        "error": run.error,
        "created_at": time(Some(&run.created_at)),
        "started_at": time(run.started_at.as_ref()),
        "finished_at": time(run.finished_at.as_ref()),
    })
}

/// One run, whole.
#[must_use]
pub fn run_whole(run: &runs::Model) -> Value {
    let mut whole = self::run(run);
    whole["input"] = json!(run.input);
    whole["output"] = json!(run.output);
    whole
}
