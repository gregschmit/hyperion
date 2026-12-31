//! What the API and the MCP tools give back. An entity never goes out as it is.

use loco_rs::prelude::*;
use serde_json::{json, Value};

use crate::{
    models::{
        agent_session_turns, agent_sessions, agent_task_runs, agent_tasks, agents, git_items,
        repos, settings as record,
    },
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
        // What the dotfiles repo's `m8r.toml` says. Nobody sets it here.
        "repos_dir": record.repos_dir,
        "ssh_public_key": record.ssh_public_key,
        "fqdn": record.fqdn,
        "memory_limit_gb": record.memory_limit_gb,
        "restart": restart.as_str(),
    })
}

#[must_use]
pub fn git_item((item, repo): &git_items::Listed) -> Value {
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
pub fn agent(agent: &agents::Model) -> Value {
    json!({
        "id": agent.id,
        "name": agent.name,
        "tool": agent.tool,
        "model": agent.model,
        "effort": agent.effort,
        "prompt": agent.prompt,
        // The one that a session starts with when it names none.
        "default": agent.default,
    })
}

/// A session in a list. `status` is where its last turn is.
#[must_use]
pub fn session((session, last): &agent_sessions::Listed) -> Value {
    json!({
        "id": session.id,
        "agent_id": session.agent_id,
        // None: it works in the directory of the clones.
        "repo_id": session.repo_id,
        // The start of its first prompt.
        "name": session.name,
        "tool": session.tool,
        "status": last.as_ref().map(|turn| turn.status.as_str()),
        "created_at": time(Some(&session.created_at)),
        "updated_at": time(Some(&session.updated_at)),
    })
}

/// One session, with its turns, the oldest first.
#[must_use]
pub fn session_whole(
    session: &agent_sessions::Model,
    turns: &[agent_session_turns::Model],
) -> Value {
    let mut whole = self::session(&(session.clone(), turns.last().cloned()));
    whole["turns"] = json!(turns.iter().map(turn).collect::<Vec<_>>());
    whole
}

/// A turn: what someone typed, what the agent got, and what it said and did.
#[must_use]
pub fn turn(turn: &agent_session_turns::Model) -> Value {
    json!({
        "id": turn.id,
        "agent_session_id": turn.agent_session_id,
        "status": turn.status,
        "command": turn.command,
        "prompt": turn.prompt,
        "input": turn.input,
        "output": turn.output,
        "error": turn.error,
        "created_at": time(Some(&turn.created_at)),
        "finished_at": time(turn.finished_at.as_ref()),
    })
}

#[must_use]
pub fn task((task, repos): &agent_tasks::Listed) -> Value {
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
        "agent_id": task.agent_id,
        "prompt": task.prompt,
        // The first of its times to come. None while it's off, and with no times.
        "next": next,
    })
}

/// A run in a list: all but what its command got and what it printed, which are long.
#[must_use]
pub fn run(run: &agent_task_runs::Model) -> Value {
    json!({
        "id": run.id,
        "agent_task_id": run.agent_task_id,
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
pub fn run_whole(run: &agent_task_runs::Model) -> Value {
    let mut whole = self::run(run);
    whole["input"] = json!(run.input);
    whole["output"] = json!(run.output);
    whole
}
