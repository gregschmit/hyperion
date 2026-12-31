use std::collections::BTreeMap;

use loco_rs::schema::table_auto_tz;
use sea_orm_migration::{prelude::*, schema::*};

#[derive(DeriveMigrationName)]
pub struct Migration;

/// A resource whose table has a new name: the old one, and the new one. A token's scope
/// names its resources by their tables.
const TABLES: [(&str, &str); 3] = [
    ("watchlist_items", "git_items"),
    ("tasks", "agent_tasks"),
    ("runs", "agent_task_runs"),
];

/// What a prompt calls the items of its run: the old names, and the new ones.
const VARIABLES: [(&str, &str); 2] = [
    ("{{ watchlist }}", "{{ git_items }}"),
    ("watchlist_items", "git_item_rows"),
];

/// m8r's own part of a prompt, as a template names it. An agent's prompt says it now, for
/// each of its tasks.
const M8R_PROMPT: &str = "{{ m8r_prompt }}";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    /// An agent is a tool with a model, an effort and a prompt, and a task names its agent
    /// in place of a command. A session is a talk with an agent, in turns. The tables say
    /// whose they are: `agent_tasks`, `agent_task_repos` and `agent_task_runs`. A run goes
    /// with its task, so one whose task is gone goes here. The watchlist's items are
    /// `git_items`. A function for each concern: `down` takes them back, the last one first.
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        agents(m).await?;
        tasks(m).await?;
        runs(m).await?;
        for table in ["runs", "task_repos", "tasks"] {
            drop(m, table).await?;
        }
        execute(m, "ALTER TABLE watchlist_items RENAME TO git_items").await?;
        sessions(m).await?;
        for table in ["tokens", "connections"] {
            rewrite(m, table, "scope", |scope| scoped(scope, false)).await?;
        }
        rewrite(m, "agent_tasks", "prompt", |prompt| {
            named(without_m8r_prompt(prompt), false)
        })
        .await?;
        // The dotfiles repo's file declares no task now, so nothing would clear this.
        execute(
            m,
            "UPDATE errors SET cleared_at = strftime('%Y-%m-%dT%H:%M:%S+00:00', 'now') \
             WHERE errors.cleared_at IS NULL AND errors.subject = 'm8r.toml tasks'",
        )
        .await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let said = tasks_that_say_it(m).await?;
        rewrite_rows(m, "agent_tasks", "prompt", |id, prompt| {
            let prompt = named(prompt, true);
            // Once: a task's own prompt can say it too.
            if said.contains(&id) && !says_m8r_prompt(&prompt) {
                format!("{M8R_PROMPT}\n\n{prompt}")
            } else {
                prompt
            }
        })
        .await?;
        for table in ["tokens", "connections"] {
            rewrite(m, table, "scope", |scope| scoped(scope, true)).await?;
        }
        drop(m, "agent_session_turns").await?;
        drop(m, "agent_sessions").await?;
        execute(m, "ALTER TABLE git_items RENAME TO watchlist_items").await?;
        no_agents(m).await
    }
}

/// The agents: one for each model and effort that a task's command names. Every task ran
/// Claude Code, so that's each one's tool. A task whose prompt started with m8r's part gets
/// an agent that says it, and another task gets one with no prompt, so each run gets what it
/// got before. The agent of the most tasks is the default. Each task keeps its agent's id in
/// a column of the old table, for `tasks` to copy.
async fn agents(m: &SchemaManager<'_>) -> Result<(), DbErr> {
    m.create_table(
        table_auto_tz(Alias::new("agents"))
            .col(big_pk_auto(Alias::new("id")))
            .col(string_uniq(Alias::new("name")))
            .col(string(Alias::new("tool")))
            .col(string(Alias::new("model")).default(""))
            .col(string(Alias::new("effort")).default(""))
            .col(text(Alias::new("prompt")).default(""))
            .col(boolean(Alias::new("default")).default(false))
            .to_owned(),
    )
    .await?;
    // One agent at most is the default. A partial index, which sea-query can't build.
    execute(
        m,
        r#"CREATE UNIQUE INDEX idx_agents_one_default ON agents ("default") WHERE "default";
           ALTER TABLE tasks ADD COLUMN agent_id integer NULL"#,
    )
    .await?;

    let (tasks, id) = (Alias::new("tasks"), Alias::new("id"));
    let rows = m
        .get_connection()
        .query_all(
            Query::select()
                .columns(
                    ["id", "command", "prompt"].map(|column| (tasks.clone(), Alias::new(column))),
                )
                .from(tasks.clone())
                .order_by((tasks.clone(), id.clone()), Order::Asc),
        )
        .await?;
    // The tasks of each agent, by the agent's model and effort, and by whether its prompt
    // is blank.
    let mut of: BTreeMap<(String, String, bool), Vec<i64>> = BTreeMap::new();
    for row in rows {
        let line: String = row.try_get("", "command")?;
        let prompt: String = row.try_get("", "prompt")?;
        let (model, effort) = model_and_effort(&line);
        of.entry((model, effort, !says_m8r_prompt(&prompt)))
            .or_default()
            .push(row.try_get("", "id")?);
    }
    let mut agents: Vec<_> = of.into_iter().collect();
    agents.sort_by_key(|(_, tasks)| std::cmp::Reverse(tasks.len()));

    let agent = Alias::new("agents");
    for (at, ((model, effort, blank), ids)) in agents.into_iter().enumerate() {
        let (words, prompt) = if blank {
            (["claude", &model, &effort, "(no m8r prompt)"], "")
        } else {
            (["claude", &model, &effort, ""], M8R_PROMPT)
        };
        let name: Vec<&str> = words.into_iter().filter(|word| !word.is_empty()).collect();
        let name = name.join(" ");
        m.exec_stmt(
            Query::insert()
                .into_table(agent.clone())
                .columns(["name", "tool", "model", "effort", "prompt", "default"].map(Alias::new))
                .values_panic([
                    name.clone().into(),
                    "claude".into(),
                    model.into(),
                    effort.into(),
                    prompt.into(),
                    (at == 0).into(),
                ])
                .to_owned(),
        )
        .await?;
        let made = m
            .get_connection()
            .query_one(
                Query::select()
                    .column((agent.clone(), id.clone()))
                    .from(agent.clone())
                    .and_where(Expr::col((agent.clone(), Alias::new("name"))).eq(name)),
            )
            .await?
            .ok_or_else(|| DbErr::Custom("the agent that was made is gone".to_string()))?;
        let agent_id: i64 = made.try_get("", "id")?;
        m.exec_stmt(
            Query::update()
                .table(tasks.clone())
                .value(Alias::new("agent_id"), agent_id)
                .and_where(Expr::col((tasks.clone(), id.clone())).is_in(ids))
                .to_owned(),
        )
        .await?;
    }
    Ok(())
}

/// The model and the effort that a command of Claude Code names: the word after `--model`
/// and the one after `--effort`. Blank where it names none, which is the tool's default.
fn model_and_effort(command: &str) -> (String, String) {
    let words: Vec<&str> = command.split_whitespace().collect();
    let after = |option: &str| {
        let at = words.iter().position(|word| *word == option);
        at.and_then(|at| words.get(at + 1))
            .map(ToString::to_string)
            .unwrap_or_default()
    };
    (after("--model"), after("--effort"))
}

/// The command that an agent's tool ran before, with its model and effort.
fn command(tool: &str, model: &str, effort: &str) -> String {
    let mut line = match tool {
        "codex" => "codex exec --dangerously-bypass-approvals-and-sandbox --json".to_string(),
        "agy" => "agy --dangerously-skip-permissions --output-format stream-json".to_string(),
        "opencode" => "opencode run --auto --format json".to_string(),
        _ => "claude -p --dangerously-skip-permissions".to_string(),
    };
    for (option, value) in [("--model", model), ("--effort", effort)] {
        if !value.is_empty() && tool != "opencode" {
            line.push_str(&format!(" {option} {value}"));
        }
    }
    if tool == "claude" {
        line.push_str(" --output-format stream-json --verbose --include-partial-messages");
    }
    line
}

/// A task, with its agent in place of its command. No task is the dotfiles repo's any
/// more, so `builtin` goes.
async fn tasks(m: &SchemaManager<'_>) -> Result<(), DbErr> {
    m.create_table(
        table_auto_tz(Alias::new("agent_tasks"))
            .col(big_pk_auto(Alias::new("id")))
            .col(string_uniq(Alias::new("name")))
            .col(big_integer(Alias::new("agent_id")))
            .col(string(Alias::new("category")).default(""))
            .col(string(Alias::new("action")).default("all"))
            .col(integer(Alias::new("max_items")).default(0))
            .col(string(Alias::new("schedule")).default(""))
            .col(boolean(Alias::new("enabled")).default(true))
            .col(text(Alias::new("prompt")).default(""))
            // An agent that a task uses stays.
            .foreign_key(
                ForeignKey::create()
                    .from(Alias::new("agent_tasks"), Alias::new("agent_id"))
                    .to(Alias::new("agents"), Alias::new("id"))
                    .on_delete(ForeignKeyAction::Restrict),
            )
            .to_owned(),
    )
    .await?;
    m.create_table(task_repos(
        "agent_task_repos",
        "agent_task_id",
        "agent_tasks",
    ))
    .await?;
    execute(
        m,
        "INSERT INTO agent_tasks (created_at, updated_at, id, name, agent_id, category, action,
                                  max_items, schedule, enabled, prompt)
         SELECT tasks.created_at, tasks.updated_at, tasks.id, tasks.name, tasks.agent_id,
                tasks.category, tasks.action, tasks.max_items, tasks.schedule, tasks.enabled,
                tasks.prompt
         FROM tasks;
         INSERT INTO agent_task_repos (agent_task_id, repo_id)
         SELECT task_repos.task_id, task_repos.repo_id FROM task_repos",
    )
    .await?;
    carry_sequence(m, "tasks", "agent_tasks").await
}

/// The repos that a task runs in, in a table by `name`.
fn task_repos(name: &str, task_id: &str, tasks: &str) -> TableCreateStatement {
    let (table, repo_id) = (Alias::new(name), Alias::new("repo_id"));
    Table::create()
        .table(table.clone())
        .col(big_integer(Alias::new(task_id)))
        .col(big_integer(repo_id.clone()))
        .primary_key(
            Index::create()
                .col(Alias::new(task_id))
                .col(repo_id.clone()),
        )
        .foreign_key(
            ForeignKey::create()
                .from(table.clone(), Alias::new(task_id))
                .to(Alias::new(tasks), Alias::new("id"))
                .on_delete(ForeignKeyAction::Cascade)
                .on_update(ForeignKeyAction::Cascade),
        )
        // A repo that a task runs in stays.
        .foreign_key(
            ForeignKey::create()
                .from(table, repo_id)
                .to(Alias::new("repos"), Alias::new("id"))
                .on_delete(ForeignKeyAction::Restrict)
                .on_update(ForeignKeyAction::Cascade),
        )
        .to_owned()
}

/// A run, which has its task for as long as it's there: the runs of a task go with it. What
/// points at a run follows: the artifacts, and the errors.
async fn runs(m: &SchemaManager<'_>) -> Result<(), DbErr> {
    m.create_table(runs_table()).await?;
    execute(
        m,
        "INSERT INTO agent_task_runs (created_at, updated_at, id, agent_task_id, name, repo_id,
                                      repo, status, command, prompt, input, output, error,
                                      started_at, finished_at)
         SELECT runs.created_at, runs.updated_at, runs.id, runs.task_id, runs.name, runs.repo_id,
                runs.repo, runs.status, runs.command, runs.prompt, runs.input, runs.output,
                runs.error, runs.started_at, runs.finished_at
         FROM runs WHERE runs.task_id IS NOT NULL;
         CREATE INDEX idx_agent_task_runs_status ON agent_task_runs (status);
         CREATE INDEX idx_agent_task_runs_agent_task_id ON agent_task_runs (agent_task_id)",
    )
    .await?;
    carry_sequence(m, "runs", "agent_task_runs").await?;
    point_at(m, "run_id", "agent_task_run_id", "agent_task_runs").await
}

/// The table of the runs. A run has a task, and goes with it.
fn runs_table() -> TableCreateStatement {
    let table = Alias::new("agent_task_runs");
    table_auto_tz(table.clone())
        .col(big_pk_auto(Alias::new("id")))
        .col(big_integer(Alias::new("agent_task_id")))
        // What the history keeps of the task and of the repo, which can change or go.
        .col(string(Alias::new("name")))
        .col(big_integer_null(Alias::new("repo_id")))
        .col(string(Alias::new("repo")))
        .col(string(Alias::new("status")).default("queued"))
        .col(string(Alias::new("command")).default(""))
        .col(text(Alias::new("prompt")).default(""))
        .col(text(Alias::new("input")).default(""))
        .col(text(Alias::new("output")).default(""))
        .col(text(Alias::new("error")).default(""))
        .col(timestamp_with_time_zone_null(Alias::new("started_at")))
        .col(timestamp_with_time_zone_null(Alias::new("finished_at")))
        .foreign_key(
            ForeignKey::create()
                .from(table.clone(), Alias::new("agent_task_id"))
                .to(Alias::new("agent_tasks"), Alias::new("id"))
                .on_delete(ForeignKeyAction::Cascade),
        )
        .foreign_key(
            ForeignKey::create()
                .from(table, Alias::new("repo_id"))
                .to(Alias::new("repos"), Alias::new("id"))
                .on_delete(ForeignKeyAction::SetNull),
        )
        .to_owned()
}

/// Make the artifacts and the errors point at the runs in `runs`, by the column `to` in
/// place of `from`. SQLite can't change what a column points at, so each table is made
/// anew. An artifact of a run that isn't there goes, and an error of one keeps no run.
async fn point_at(m: &SchemaManager<'_>, from: &str, to: &str, runs: &str) -> Result<(), DbErr> {
    let mut artifacts = table_auto_tz(Alias::new("new_artifacts"));
    artifacts
        .col(big_pk_auto(Alias::new("id")))
        .col(string(Alias::new("name")).default(""))
        .col(string(Alias::new("url")).default(""))
        .col(text(Alias::new("html")).default(""))
        .check(Expr::cust("(url = '') <> (html = '')"))
        .check(Expr::cust(format!(
            "(dashboard_id IS NULL) <> ({to} IS NULL)"
        )));
    // Publishing again under the same name replaces that artifact. SQLite allows multiple
    // NULLs in a unique index, so only the index for its owner applies.
    for (column, parent) in [("dashboard_id", "dashboards"), (to, runs)] {
        artifacts
            .col(big_integer_null(Alias::new(column)))
            .foreign_key(
                ForeignKey::create()
                    .from(Alias::new("new_artifacts"), Alias::new(column))
                    .to(Alias::new(parent), Alias::new("id"))
                    .on_delete(ForeignKeyAction::Cascade),
            )
            .index(
                Index::create()
                    .unique()
                    .col(Alias::new(column))
                    .col(Alias::new("name")),
            );
    }
    m.create_table(artifacts.to_owned()).await?;

    m.create_table(
        table_auto_tz(Alias::new("new_errors"))
            .col(big_pk_auto(Alias::new("id")))
            // What it's about, such as `task 3 in rgnets/rxg`. What clears it names the same.
            .col(string(Alias::new("subject")))
            .col(text(Alias::new("message")).default(""))
            // When it was cleared. Until then, every page shows it.
            .col(timestamp_with_time_zone_null(Alias::new("cleared_at")))
            // The run that failed, if one did.
            .col(big_integer_null(Alias::new(to)))
            // The table says `ON UPDATE` as it did, so going back makes the same one.
            .foreign_key(
                ForeignKey::create()
                    .from(Alias::new("new_errors"), Alias::new(to))
                    .to(Alias::new(runs), Alias::new("id"))
                    .on_delete(ForeignKeyAction::SetNull)
                    .on_update(ForeignKeyAction::NoAction),
            )
            .to_owned(),
    )
    .await?;

    execute(
        m,
        &format!(
            "INSERT INTO new_artifacts (created_at, updated_at, id, name, url, html,
                                        dashboard_id, {to})
             SELECT artifacts.created_at, artifacts.updated_at, artifacts.id, artifacts.name,
                    artifacts.url, artifacts.html, artifacts.dashboard_id, artifacts.{from}
             FROM artifacts
             WHERE artifacts.{from} IS NULL OR artifacts.{from} IN (SELECT {runs}.id FROM {runs});
             INSERT INTO new_errors (created_at, updated_at, id, subject, message, cleared_at,
                                     {to})
             SELECT errors.created_at, errors.updated_at, errors.id, errors.subject,
                    errors.message, errors.cleared_at,
                    (SELECT {runs}.id FROM {runs} WHERE {runs}.id = errors.{from})
             FROM errors"
        ),
    )
    .await?;
    for table in ["artifacts", "errors"] {
        let new = format!("new_{table}");
        carry_sequence(m, table, &new).await?;
        drop(m, table).await?;
        execute(m, &format!("ALTER TABLE {new} RENAME TO {table}")).await?;
    }
    // A subject has one open error at most. A partial index, which sea-query can't build.
    execute(
        m,
        "CREATE UNIQUE INDEX idx_errors_one_open ON errors (subject) WHERE cleared_at IS NULL",
    )
    .await
}

/// A session is a talk with an agent, and a turn is one prompt of it with the agent's
/// answer. A session goes with its agent, and a turn with its session. `tool` is the tool
/// that has the talk, and `conversation` is the tool's own name for it, which the next turn
/// takes up.
async fn sessions(m: &SchemaManager<'_>) -> Result<(), DbErr> {
    let sessions = Alias::new("agent_sessions");
    m.create_table(
        table_auto_tz(sessions.clone())
            .col(big_pk_auto(Alias::new("id")))
            .col(big_integer(Alias::new("agent_id")))
            // The repo whose clone it works in. None: the directory of the clones.
            .col(big_integer_null(Alias::new("repo_id")))
            // The start of its first prompt, for a list.
            .col(string(Alias::new("name")).default(""))
            // The tool that it began with, and the tool's own name for the talk.
            .col(string(Alias::new("tool")))
            .col(string(Alias::new("conversation")).default(""))
            .foreign_key(
                ForeignKey::create()
                    .from(sessions.clone(), Alias::new("agent_id"))
                    .to(Alias::new("agents"), Alias::new("id"))
                    .on_delete(ForeignKeyAction::Cascade),
            )
            .foreign_key(
                ForeignKey::create()
                    .from(sessions.clone(), Alias::new("repo_id"))
                    .to(Alias::new("repos"), Alias::new("id"))
                    .on_delete(ForeignKeyAction::SetNull),
            )
            .to_owned(),
    )
    .await?;

    let turns = Alias::new("agent_session_turns");
    m.create_table(
        table_auto_tz(turns.clone())
            .col(big_pk_auto(Alias::new("id")))
            .col(big_integer(Alias::new("agent_session_id")))
            .col(string(Alias::new("status")).default("running"))
            .col(string(Alias::new("command")).default(""))
            .col(text(Alias::new("prompt")).default(""))
            .col(text(Alias::new("input")).default(""))
            .col(text(Alias::new("output")).default(""))
            .col(text(Alias::new("error")).default(""))
            .col(timestamp_with_time_zone_null(Alias::new("finished_at")))
            .foreign_key(
                ForeignKey::create()
                    .from(turns, Alias::new("agent_session_id"))
                    .to(sessions, Alias::new("id"))
                    .on_delete(ForeignKeyAction::Cascade),
            )
            .to_owned(),
    )
    .await?;
    for index in [
        "CREATE INDEX idx_agent_sessions_agent_id ON agent_sessions (agent_id)",
        "CREATE INDEX idx_agent_session_turns_agent_session_id \
         ON agent_session_turns (agent_session_id)",
        "CREATE INDEX idx_agent_session_turns_status ON agent_session_turns (status)",
    ] {
        execute(m, index).await?;
    }
    Ok(())
}

/// The tasks whose agent's prompt starts with m8r's part. Going back, each of them says it
/// itself again.
async fn tasks_that_say_it(m: &SchemaManager<'_>) -> Result<Vec<i64>, DbErr> {
    let (tasks, agents, id) = (
        Alias::new("agent_tasks"),
        Alias::new("agents"),
        Alias::new("id"),
    );
    let rows = m
        .get_connection()
        .query_all(
            Query::select()
                .column((tasks.clone(), id.clone()))
                .column((agents.clone(), Alias::new("prompt")))
                .from(tasks.clone())
                .inner_join(
                    agents.clone(),
                    Expr::col((agents.clone(), id.clone()))
                        .equals((tasks.clone(), Alias::new("agent_id"))),
                ),
        )
        .await?;
    let mut said = Vec::new();
    for row in rows {
        let prompt: String = row.try_get("", "prompt")?;
        if says_m8r_prompt(&prompt) {
            said.push(row.try_get("", "id")?);
        }
    }
    Ok(said)
}

/// The table of the runs as the release before had it, with its index: the SQL that SQLite
/// kept for it, word for word. That table grew a column at a time, so its columns aren't in
/// the order that a new table would have them in. The steps further back change it by its
/// columns' names, and a database that went back must be one that never left.
const RUNS_BEFORE: &str = r#"
    CREATE TABLE "runs" (
      "created_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
      "updated_at" timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
      "id" integer NOT NULL PRIMARY KEY AUTOINCREMENT,
      "name" varchar NOT NULL,
      "repo" varchar NOT NULL,
      "status" varchar NOT NULL DEFAULT 'queued',
      "input" text NOT NULL DEFAULT '',
      "output" text NOT NULL DEFAULT '',
      "error" text NOT NULL DEFAULT '',
      "started_at" timestamp_with_timezone_text NULL,
      "finished_at" timestamp_with_timezone_text NULL,
      "command" varchar NOT NULL DEFAULT '',
      "task_id" bigint REFERENCES "tasks" (id) ON DELETE SET NULL,
      repo_id bigint REFERENCES repos (id) ON DELETE SET NULL,
      "prompt" text NOT NULL DEFAULT ''
    );
    CREATE INDEX "idx_runs_status" ON "runs" ("status")"#;

/// A task has a command again: the one of its agent's tool, with the agent's model and
/// effort. A run can have no task again, and it stays when its task goes. The agents go, and
/// the sessions with them.
async fn no_agents(m: &SchemaManager<'_>) -> Result<(), DbErr> {
    m.create_table(
        table_auto_tz(Alias::new("tasks"))
            .col(big_pk_auto(Alias::new("id")))
            .col(string_uniq(Alias::new("name")))
            .col(string(Alias::new("category")).default(""))
            .col(integer(Alias::new("max_items")).default(0))
            .col(string(Alias::new("command")).default(""))
            .col(text(Alias::new("prompt")).default(""))
            .col(boolean(Alias::new("enabled")).default(true))
            .col(string(Alias::new("action")).default("all"))
            .col(string(Alias::new("schedule")).default(""))
            .col(boolean(Alias::new("builtin")).default(false))
            .to_owned(),
    )
    .await?;
    m.create_table(task_repos("task_repos", "task_id", "tasks"))
        .await?;
    execute(m, RUNS_BEFORE).await?;
    execute(
        m,
        "INSERT INTO tasks (created_at, updated_at, id, name, category, max_items, prompt,
                            enabled, action, schedule)
         SELECT agent_tasks.created_at, agent_tasks.updated_at, agent_tasks.id, agent_tasks.name,
                agent_tasks.category, agent_tasks.max_items, agent_tasks.prompt,
                agent_tasks.enabled, agent_tasks.action, agent_tasks.schedule
         FROM agent_tasks;
         INSERT INTO task_repos (task_id, repo_id)
         SELECT agent_task_repos.agent_task_id, agent_task_repos.repo_id FROM agent_task_repos;
         INSERT INTO runs (created_at, updated_at, id, task_id, name, repo_id, repo, status,
                           command, prompt, input, output, error, started_at, finished_at)
         SELECT agent_task_runs.created_at, agent_task_runs.updated_at, agent_task_runs.id,
                agent_task_runs.agent_task_id, agent_task_runs.name, agent_task_runs.repo_id,
                agent_task_runs.repo, agent_task_runs.status, agent_task_runs.command,
                agent_task_runs.prompt, agent_task_runs.input, agent_task_runs.output,
                agent_task_runs.error, agent_task_runs.started_at, agent_task_runs.finished_at
         FROM agent_task_runs",
    )
    .await?;
    carry_sequence(m, "agent_tasks", "tasks").await?;
    carry_sequence(m, "agent_task_runs", "runs").await?;

    let (agents, tasks, id) = (Alias::new("agents"), Alias::new("tasks"), Alias::new("id"));
    let agent_tasks = Alias::new("agent_tasks");
    let rows = m
        .get_connection()
        .query_all(
            Query::select()
                .columns(
                    ["id", "tool", "model", "effort"]
                        .map(|column| (agents.clone(), Alias::new(column))),
                )
                .from(agents.clone()),
        )
        .await?;
    for row in rows {
        let agent_id: i64 = row.try_get("", "id")?;
        let (tool, model, effort): (String, String, String) = (
            row.try_get("", "tool")?,
            row.try_get("", "model")?,
            row.try_get("", "effort")?,
        );
        let its = Query::select()
            .column((agent_tasks.clone(), id.clone()))
            .from(agent_tasks.clone())
            .and_where(Expr::col((agent_tasks.clone(), Alias::new("agent_id"))).eq(agent_id))
            .to_owned();
        m.exec_stmt(
            Query::update()
                .table(tasks.clone())
                .value(Alias::new("command"), command(&tool, &model, &effort))
                .and_where(Expr::col((tasks.clone(), id.clone())).in_subquery(its))
                .to_owned(),
        )
        .await?;
    }

    point_at(m, "agent_task_run_id", "run_id", "runs").await?;
    for table in [
        "agent_task_runs",
        "agent_task_repos",
        "agent_tasks",
        "agents",
    ] {
        drop(m, table).await?;
    }
    Ok(())
}

async fn execute(m: &SchemaManager<'_>, sql: &str) -> Result<(), DbErr> {
    m.get_connection().execute_unprepared(sql).await?;
    Ok(())
}

async fn drop(m: &SchemaManager<'_>, table: &str) -> Result<(), DbErr> {
    execute(m, &format!("DROP TABLE {table}")).await
}

/// Give the table `new` the count of ids that `old` got to, so no id comes again that a row
/// of `old` had before it went.
async fn carry_sequence(m: &SchemaManager<'_>, old: &str, new: &str) -> Result<(), DbErr> {
    execute(
        m,
        &format!(
            "DELETE FROM sqlite_sequence WHERE sqlite_sequence.name = '{new}';
             INSERT INTO sqlite_sequence (name, seq)
             SELECT '{new}', sqlite_sequence.seq FROM sqlite_sequence
             WHERE sqlite_sequence.name = '{old}'"
        ),
    )
    .await
}

/// A scope with each resource by its table's new name, or with `back`, by its old one. Only a
/// whole name counts, so no other word changes.
fn scoped(scope: &str, back: bool) -> String {
    let resources = scope.split(',').map(|resource| {
        let renamed = TABLES.iter().find_map(|&(old, new)| {
            let (from, to) = if back { (new, old) } else { (old, new) };
            (resource == from).then_some(to)
        });
        renamed.unwrap_or(resource)
    });
    resources.collect::<Vec<_>>().join(",")
}

/// A prompt that calls its run's items by their new names, or with `back`, by their old ones.
fn named(prompt: &str, back: bool) -> String {
    VARIABLES
        .iter()
        .fold(prompt.to_string(), |prompt, &(old, new)| {
            let (from, to) = if back { (new, old) } else { (old, new) };
            prompt.replace(from, to)
        })
}

/// Whether a prompt starts with m8r's part.
fn says_m8r_prompt(prompt: &str) -> bool {
    prompt.trim_start().starts_with(M8R_PROMPT)
}

/// A task's prompt without m8r's part at its start, which its agent's prompt says now.
fn without_m8r_prompt(prompt: &str) -> &str {
    match prompt.trim_start().strip_prefix(M8R_PROMPT) {
        Some(rest) => rest.trim_start_matches(['\n', '\r']),
        None => prompt,
    }
}

/// Put what `rewritten` makes of `column` in each row of `table` where that's something else.
async fn rewrite(
    m: &SchemaManager<'_>,
    table: &str,
    column: &str,
    rewritten: impl Fn(&str) -> String + Send,
) -> Result<(), DbErr> {
    rewrite_rows(m, table, column, move |_, held| rewritten(held)).await
}

/// The same, where what a row gets depends on which row it is: `rewritten` takes its id too.
async fn rewrite_rows(
    m: &SchemaManager<'_>,
    table: &str,
    column: &str,
    rewritten: impl Fn(i64, &str) -> String + Send,
) -> Result<(), DbErr> {
    let (table, id, text) = (Alias::new(table), Alias::new("id"), Alias::new(column));
    // Each column has its table's name before it. A connection of the pool may know an older
    // schema, and SQLite takes a bare quoted name that it doesn't know for text.
    let rows = m
        .get_connection()
        .query_all(
            Query::select()
                .columns([(table.clone(), id.clone()), (table.clone(), text.clone())])
                .from(table.clone()),
        )
        .await?;
    for row in rows {
        let row_id: i64 = row.try_get("", "id")?;
        let held: String = row.try_get("", column)?;
        let new = rewritten(row_id, &held);
        if new == held {
            continue;
        }
        m.exec_stmt(
            Query::update()
                .table(table.clone())
                .value(text.clone(), new)
                .and_where(Expr::col((table.clone(), id.clone())).eq(row_id))
                .to_owned(),
        )
        .await?;
    }
    Ok(())
}
