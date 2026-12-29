use std::collections::BTreeMap;

use loco_rs::schema::{
    add_column, create_table, drop_table, remove_column, rename_column, table_auto_tz, ColType,
};
use sea_orm_migration::{prelude::*, schema::*};

/// What names a unit of work: its table, the table of its repos, the column that points at
/// it, and the word for one in an error's subject. A token's scope names the table.
struct Names {
    table: &'static str,
    repos: &'static str,
    id: &'static str,
    one: &'static str,
}

const SCHEDULE: Names = Names {
    table: "schedules",
    repos: "schedule_repos",
    id: "schedule_id",
    one: "schedule",
};

const TASK: Names = Names {
    table: "tasks",
    repos: "task_repos",
    id: "task_id",
    one: "task",
};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    /// A function for each concern. `down` takes them back, the last one first.
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        rename(m, &SCHEDULE, &TASK).await?;
        default_when_to_blank(m).await?;
        settings(m).await?;
        write_paths(m, &from_repos_dir).await?;
        run_prompts(m).await?;
        oauth(m).await?;
        sign_in(m).await?;
        tools(m).await?;
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        no_tools(m).await?;
        no_sign_in(m).await?;
        drop_oauth(m).await?;
        no_run_prompts(m).await?;
        // The record says where the clones are, so it goes after the paths are back.
        let repos_dir = repos_dir(m).await?;
        write_paths(m, &|path| from_home(path, &repos_dir)).await?;
        drop_table(m, "settings").await?;
        // `when` keeps its blank default: SQLite adds no NOT NULL column without one.
        rename(m, &TASK, &SCHEDULE).await?;
        Ok(())
    }
}

/// Give a unit of work the names of `to`: a schedule is a task, which runs at its times or
/// when asked. SQLite keeps the rows, and a foreign key follows the name of what it points at.
async fn rename(m: &SchemaManager<'_>, from: &Names, to: &Names) -> Result<(), DbErr> {
    for (old, new) in [(from.table, to.table), (from.repos, to.repos)] {
        m.rename_table(
            Table::rename()
                .table(Alias::new(old), Alias::new(new))
                .to_owned(),
        )
        .await?;
    }
    for table in [to.repos, "runs"] {
        rename_column(m, table, from.id, to.id).await?;
    }

    // A scope is a list of resources, and a resource is its table's name. Only a whole name
    // counts, so no other word changes.
    rewrite(m, "tokens", "scope", |scope| {
        let resources = scope.split(',').map(|resource| {
            if resource == from.table {
                to.table
            } else {
                resource
            }
        });
        resources.collect::<Vec<_>>().join(",")
    })
    .await?;

    // An error's subject is `tasks` when there's none, and `task 3 in ~/git/rxg` when a run
    // failed. The scheduler's subject is another word, and it stays.
    let one = format!("{} ", from.one);
    rewrite(m, "errors", "subject", |subject| {
        if subject == from.table {
            return to.table.to_string();
        }
        match subject.strip_prefix(&one) {
            Some(rest) => format!("{} {rest}", to.one),
            None => subject.to_string(),
        }
    })
    .await
}

/// Put what `rewritten` makes of `column` in each row of `table` where that's something else.
async fn rewrite(
    m: &SchemaManager<'_>,
    table: &str,
    column: &str,
    rewritten: impl Fn(&str) -> String + Send,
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
        let new = rewritten(&held);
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

/// A task with no times runs only when asked, so a blank `when` says something, and it's the
/// default. SQLite can't change a column's default: a new column takes the old one's place,
/// and it's the table's last.
async fn default_when_to_blank(m: &SchemaManager<'_>) -> Result<(), DbErr> {
    m.get_connection()
        .execute_unprepared(
            r#"ALTER TABLE tasks ADD COLUMN times varchar NOT NULL DEFAULT '';
               UPDATE tasks SET times = tasks."when";
               ALTER TABLE tasks DROP COLUMN "when";
               ALTER TABLE tasks RENAME COLUMN times TO "when";"#,
        )
        .await?;
    Ok(())
}

/// Where the clones are, until the settings record says another place.
const REPOS_DIR: &str = "~/git";

/// The settings record: one row, which says who m8r is on its host and where its clones are.
/// The check keeps it at one row, and the row is there from the start. `fqdn` is the name
/// that people reach m8r at. `memory_limit_gb` has no value until someone gives it one: with
/// none, the limit is a share of the system's memory.
async fn settings(m: &SchemaManager<'_>) -> Result<(), DbErr> {
    m.create_table(
        table_auto_tz(Alias::new("settings"))
            .col(big_pk_auto(Alias::new("id")))
            .col(string(Alias::new("username")).default(""))
            .col(string(Alias::new("dotfiles_repo")).default(""))
            .col(string(Alias::new("repos_dir")).default(REPOS_DIR))
            .col(string(Alias::new("ssh_public_key")).default(""))
            .col(text(Alias::new("ssh_private_key")).default(""))
            .col(string(Alias::new("fqdn")).default(""))
            .col(integer_null(Alias::new("memory_limit_gb")))
            .check(Expr::cust("id = 1"))
            .check(Expr::cust("memory_limit_gb > 0"))
            .to_owned(),
    )
    .await?;
    m.get_connection()
        .execute_unprepared("INSERT INTO settings (id) VALUES (1)")
        .await?;
    Ok(())
}

/// What the settings record has for `repos_dir`.
async fn repos_dir(m: &SchemaManager<'_>) -> Result<String, DbErr> {
    let (settings, repos_dir) = (Alias::new("settings"), Alias::new("repos_dir"));
    let row = m
        .get_connection()
        .query_one(
            Query::select()
                .column((settings.clone(), repos_dir))
                .from(settings),
        )
        .await?;
    match row {
        Some(row) => row.try_get("", "repos_dir"),
        None => Ok(REPOS_DIR.to_string()),
    }
}

/// A repo's path that is from the home, written as one from `repos_dir`, which starts as
/// `~/git`. It names the same directory: `~/git/group/project` and `git/group/project` are
/// `group/project`, and another path that starts with no `/` and no `~` gets `~/` before it.
/// A path that says its whole place stays, and so does a blank one, which names no clone.
fn from_repos_dir(path: &str) -> String {
    let written = path.trim();
    if written.is_empty() || written.starts_with('/') {
        return path.to_string();
    }
    // With one slash more, what followed `~/` was a full path, and that path was the clone.
    // Such a path is in the home now, so this one says its full path.
    if let Some(full) = written
        .strip_prefix("~/")
        .filter(|rest| rest.starts_with('/'))
    {
        return full.to_string();
    }
    let in_git = written
        .strip_prefix("~/git/")
        .or_else(|| written.strip_prefix("git/"))
        .map(|rest| rest.trim_start_matches('/'))
        // What's left must still be a path from `repos_dir`, and the same one when it's read:
        // a path's own first space would be taken for a space around it.
        .filter(|rest| !rest.is_empty() && !rest.starts_with('~') && rest.trim_start() == *rest);
    match in_git {
        Some(rest) => rest.to_string(),
        None if written.starts_with('~') => path.to_string(),
        None => format!("~/{written}"),
    }
}

/// The other way: a path from `repos_dir` gets that directory before it, so it's from the
/// home again, or says its whole place.
fn from_home(path: &str, repos_dir: &str) -> String {
    let written = path.trim();
    if written.is_empty() || written.starts_with('/') {
        return path.to_string();
    }
    if written.starts_with('~') {
        return one_slash(written).unwrap_or_else(|| path.to_string());
    }
    let dir = repos_dir.trim();
    let dir = one_slash(dir).unwrap_or_else(|| dir.to_string());
    match dir.as_str() {
        "" => format!("~/{written}"),
        dir => format!("{}/{written}", dir.trim_end_matches('/')),
    }
}

/// A place in the home that's written with more than one slash after `~`, with one. The
/// release before takes what follows `~/` as it is, so one more slash is a full path there,
/// out of the home. None: `written` has no such slash.
fn one_slash(written: &str) -> Option<String> {
    let inside = written.strip_prefix("~/")?;
    inside
        .starts_with('/')
        .then(|| format!("~/{}", inside.trim_start_matches('/')))
}

/// An error's subject with its repo's path as `written` makes it: `repo <path>` and
/// `task <id> in <path>` hold one. Another subject stays.
fn subject(subject: &str, written: &(dyn Fn(&str) -> String + Sync)) -> String {
    if let Some(path) = subject.strip_prefix("repo ") {
        return format!("repo {}", written(path));
    }
    let of_task = subject
        .strip_prefix("task ")
        .and_then(|rest| rest.split_once(" in "));
    match of_task {
        Some((id, path)) if !id.is_empty() && id.bytes().all(|digit| digit.is_ascii_digit()) => {
            format!("task {id} in {}", written(path))
        }
        _ => subject.to_string(),
    }
}

/// A row's text, and what it becomes.
struct Change {
    id: i64,
    held: String,
    new: String,
}

/// Write each repo's path as `written` does: in `repos`, and where a copy of it is, which is
/// a run's `repo` and the subject of a repo's or a task's error.
async fn write_paths(
    m: &SchemaManager<'_>,
    written: &(dyn Fn(&str) -> String + Sync),
) -> Result<(), DbErr> {
    let repos = changes(m, "repos", "path", |_| {}, written).await?;
    // Two repos with one path can't be, and this migration can't say which of them goes.
    if let Some(same) = together(&repos).first() {
        return Err(DbErr::Migration(format!(
            "The repos \"{}\" and \"{}\" are one clone, and a clone is one repo. Remove one of \
             them, and then update again.",
            same[0].held, same[1].held
        )));
    }
    put(m, "repos", "path", &repos).await?;

    rewrite(m, "runs", "repo", |repo| written(repo)).await?;

    let (errors, cleared_at) = (Alias::new("errors"), Alias::new("cleared_at"));
    let of_subject = |held: &str| subject(held, written);
    // A subject has one open error. Open errors that get one subject were about one clone:
    // the newest stays open, and the others are over.
    let open = changes(
        m,
        "errors",
        "subject",
        |rows| {
            rows.and_where(Expr::col((errors.clone(), cleared_at.clone())).is_null());
        },
        &of_subject,
    )
    .await?;
    let older: Vec<i64> = together(&open)
        .iter()
        .flat_map(|same| &same[..same.len() - 1])
        .map(|change| change.id)
        .collect();
    if !older.is_empty() {
        m.exec_stmt(
            Query::update()
                .table(errors.clone())
                .value(
                    cleared_at.clone(),
                    Expr::cust("strftime('%Y-%m-%dT%H:%M:%f+00:00', 'now')"),
                )
                .and_where(Expr::col((errors.clone(), Alias::new("id"))).is_in(older.clone()))
                .to_owned(),
        )
        .await?;
    }
    let open: Vec<Change> = open
        .into_iter()
        .filter(|change| !older.contains(&change.id))
        .collect();
    put(m, "errors", "subject", &open).await?;

    // The cleared ones, where a subject is there any number of times.
    let cleared = changes(
        m,
        "errors",
        "subject",
        |rows| {
            rows.and_where(Expr::col((errors.clone(), cleared_at.clone())).is_not_null());
        },
        &of_subject,
    )
    .await?;
    put(m, "errors", "subject", &cleared).await
}

/// What `written` makes of `column` in each row of `table` that `only` keeps: all of them,
/// with the ones that stay as they are.
async fn changes(
    m: &SchemaManager<'_>,
    table: &str,
    column: &str,
    only: impl FnOnce(&mut SelectStatement) + Send,
    written: &(dyn Fn(&str) -> String + Sync),
) -> Result<Vec<Change>, DbErr> {
    let (table, id, text) = (Alias::new(table), Alias::new("id"), Alias::new(column));
    let mut rows = Query::select();
    rows.columns([(table.clone(), id.clone()), (table.clone(), text)])
        .from(table.clone())
        .order_by((table, id), Order::Asc);
    only(&mut rows);
    let mut changes = Vec::new();
    for row in m.get_connection().query_all(&rows).await? {
        let held: String = row.try_get("", column)?;
        changes.push(Change {
            id: row.try_get("", "id")?,
            new: written(&held),
            held,
        });
    }
    Ok(changes)
}

/// The rows that get one text, where more than one does: the oldest first.
fn together(changes: &[Change]) -> Vec<Vec<&Change>> {
    let mut by_text: BTreeMap<&str, Vec<&Change>> = BTreeMap::new();
    for change in changes {
        by_text.entry(&change.new).or_default().push(change);
    }
    by_text
        .into_values()
        .filter(|same| same.len() > 1)
        .collect()
}

/// Put each new text in its row of `table`, where the column takes a text once. A row may
/// get the text that another row still holds, so each row that changes first steps aside,
/// to a text that no row has: one that's longer than them all.
async fn put(
    m: &SchemaManager<'_>,
    table: &str,
    column: &str,
    changes: &[Change],
) -> Result<(), DbErr> {
    let (table, id, text) = (Alias::new(table), Alias::new("id"), Alias::new(column));
    let longest = changes
        .iter()
        .map(|change| change.held.len().max(change.new.len()))
        .max()
        .unwrap_or_default();
    let aside = |change: &Change| format!("{}{}", " ".repeat(longest + 1), change.id);
    let changed = || changes.iter().filter(|change| change.new != change.held);
    for (change, new) in changed()
        .map(|change| (change, aside(change)))
        .chain(changed().map(|change| (change, change.new.clone())))
    {
        m.exec_stmt(
            Query::update()
                .table(table.clone())
                .value(text.clone(), new)
                .and_where(Expr::col((table.clone(), id.clone())).eq(change.id))
                .to_owned(),
        )
        .await?;
    }
    Ok(())
}

/// A run can carry a prompt of its own, so `prompt` is that one. What the command got on
/// stdin is `input`: each run keeps there the text that it has.
async fn run_prompts(m: &SchemaManager<'_>) -> Result<(), DbErr> {
    rename_column(m, "runs", "prompt", "input").await?;
    add_column(m, "runs", "prompt", ColType::TextWithDefault(String::new())).await
}

/// A run has one text again: what its command got. Its own prompt goes. So does a run that
/// waits with one: the release before would start it without what it was asked.
async fn no_run_prompts(m: &SchemaManager<'_>) -> Result<(), DbErr> {
    let asked = "DELETE FROM runs WHERE runs.status = 'queued' AND runs.prompt <> ''";
    m.get_connection().execute_unprepared(asked).await?;
    remove_column(m, "runs", "prompt").await?;
    rename_column(m, "runs", "input", "prompt").await
}

/// The MCP endpoint's OAuth: the clients that asked for a connection, and each connection
/// that the owner approved. A connection keeps the digests of its code and its tokens, as
/// `tokens` keeps a token's. A client that goes takes its connections with it.
async fn oauth(m: &SchemaManager<'_>) -> Result<(), DbErr> {
    m.create_table(
        table_auto_tz(Alias::new("oauth_clients"))
            .col(big_pk_auto(Alias::new("id")))
            .col(string_uniq(Alias::new("client_id")))
            .col(string(Alias::new("client_name")).default(""))
            .col(text(Alias::new("redirect_uris")).default(""))
            .to_owned(),
    )
    .await?;

    m.create_table(
        table_auto_tz(Alias::new("connections"))
            .col(big_pk_auto(Alias::new("id")))
            .col(big_integer(Alias::new("oauth_client_id")))
            .col(string(Alias::new("scope")))
            .col(string(Alias::new("resource")))
            .col(string(Alias::new("redirect_uri")))
            .col(string(Alias::new("code_challenge")))
            .col(string_uniq(Alias::new("code_digest")))
            .col(timestamp_with_time_zone(Alias::new("code_expires_at")))
            .col(string(Alias::new("access_digest")).default(""))
            .col(timestamp_with_time_zone_null(Alias::new(
                "access_expires_at",
            )))
            .col(string(Alias::new("family_digest")).default(""))
            .col(string(Alias::new("refresh_digest")).default(""))
            .col(timestamp_with_time_zone_null(Alias::new(
                "refresh_expires_at",
            )))
            .col(timestamp_with_time_zone_null(Alias::new("last_used_at")))
            .foreign_key(
                ForeignKey::create()
                    .from(Alias::new("connections"), Alias::new("oauth_client_id"))
                    .to(Alias::new("oauth_clients"), Alias::new("id"))
                    .on_delete(ForeignKeyAction::Cascade),
            )
            .to_owned(),
    )
    .await?;

    // A connection has no tokens until its code is exchanged, so these are blank at first:
    // only one that's there must be the only one.
    m.get_connection()
        .execute_unprepared(
            "CREATE UNIQUE INDEX idx_connections_one_access_digest \
             ON connections (access_digest) WHERE access_digest <> ''; \
             CREATE UNIQUE INDEX idx_connections_one_family_digest \
             ON connections (family_digest) WHERE family_digest <> '';",
        )
        .await?;
    Ok(())
}

async fn drop_oauth(m: &SchemaManager<'_>) -> Result<(), DbErr> {
    drop_table(m, "connections").await?;
    drop_table(m, "oauth_clients").await
}

/// How a person gets in. A session is a row: its cookie carries a random id, and the row
/// keeps the id's digest, so m8r can end a session. A passkey that goes takes its sessions
/// with it: those that it started, and one that a sign-in code started (`by_code`) and that
/// added it. A sign-in code is for a device with no passkey yet: it's short, it works one
/// time, and m8r keeps its digest. A session that goes takes the codes that it made with
/// it. No link signs anyone in, so the table of the links that were used goes.
async fn sign_in(m: &SchemaManager<'_>) -> Result<(), DbErr> {
    m.create_table(
        table_auto_tz(Alias::new("sessions"))
            .col(big_pk_auto(Alias::new("id")))
            .col(string_uniq(Alias::new("digest")))
            .col(big_integer_null(Alias::new("passkey_id")))
            .col(boolean(Alias::new("by_code")).default(false))
            .col(timestamp_with_time_zone(Alias::new("last_used_at")))
            .col(timestamp_with_time_zone(Alias::new("expires_at")))
            .foreign_key(
                ForeignKey::create()
                    .from(Alias::new("sessions"), Alias::new("passkey_id"))
                    .to(Alias::new("passkeys"), Alias::new("id"))
                    .on_delete(ForeignKeyAction::Cascade),
            )
            .to_owned(),
    )
    .await?;

    m.create_table(
        table_auto_tz(Alias::new("sign_in_codes"))
            .col(big_pk_auto(Alias::new("id")))
            .col(string_uniq(Alias::new("digest")))
            .col(big_integer_null(Alias::new("session_id")))
            .col(timestamp_with_time_zone(Alias::new("expires_at")))
            .col(timestamp_with_time_zone_null(Alias::new("used_at")))
            .foreign_key(
                ForeignKey::create()
                    .from(Alias::new("sign_in_codes"), Alias::new("session_id"))
                    .to(Alias::new("sessions"), Alias::new("id"))
                    .on_delete(ForeignKeyAction::Cascade),
            )
            .to_owned(),
    )
    .await?;

    drop_table(m, "used_links").await
}

/// The sessions and the codes go, so everyone signs in anew. The table of used links is
/// back as the first migration made it, with no rows: the links that it knew are long over.
async fn no_sign_in(m: &SchemaManager<'_>) -> Result<(), DbErr> {
    drop_table(m, "sign_in_codes").await?;
    drop_table(m, "sessions").await?;
    create_table(
        m,
        "used_links",
        &[
            ("id", ColType::PkAuto),
            ("token_id", ColType::StringUniq),
            ("expires_at", ColType::TimestampWithTimeZone),
        ],
        &[],
    )
    .await
}

/// The tools that the dotfiles repo's `m8r.toml` declares: a row for each, by its name, with
/// what its commands last said. `version` is the first line of what its `version` command
/// printed, and `installed` says whether that command succeeded. `status` is what its
/// `status` command printed, and `signed_in` says whether that one succeeded. Each of the
/// two has no value while m8r hasn't asked, or the tool has no such command. `error` says
/// why the tool's `install` or `update` failed when m8r last ran one of them. The settings
/// record says when the last update of them all ended.
async fn tools(m: &SchemaManager<'_>) -> Result<(), DbErr> {
    m.create_table(
        table_auto_tz(Alias::new("tools"))
            .col(big_pk_auto(Alias::new("id")))
            .col(string_uniq(Alias::new("name")))
            .col(string(Alias::new("version")).default(""))
            .col(boolean_null(Alias::new("installed")))
            .col(text(Alias::new("status")).default(""))
            .col(boolean_null(Alias::new("signed_in")))
            .col(text(Alias::new("error")).default(""))
            .col(timestamp_with_time_zone_null(Alias::new("checked_at")))
            .to_owned(),
    )
    .await?;
    add_column(
        m,
        "settings",
        "tools_updated_at",
        ColType::TimestampWithTimeZoneNull,
    )
    .await
}

async fn no_tools(m: &SchemaManager<'_>) -> Result<(), DbErr> {
    remove_column(m, "settings", "tools_updated_at").await?;
    drop_table(m, "tools").await
}
