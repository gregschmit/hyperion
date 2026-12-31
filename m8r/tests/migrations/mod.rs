//! The way from an older database to this one: an update mustn't lose what it says it keeps.

use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use loco_rs::prelude::*;
use m8r::{
    models::{
        errors, repos, runs, settings as record, task_repos, tasks, tokens,
        watchlist_items::{self, Filter},
    },
    prompts::Context,
};
use migration::{schema, Migrator, MigratorTrait};
use sea_orm::{
    sea_query::{Alias, Query},
    Database, DbBackend, Statement,
};

/// A database of its own, with no migration run yet.
async fn empty(name: &str) -> DatabaseConnection {
    let dir = std::env::current_dir().unwrap().join("target/test-data");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("{name}.sqlite"));
    let _ = fs::remove_file(&file);
    Database::connect(format!("sqlite://{}?mode=rwc", file.display()))
        .await
        .unwrap()
}

/// What a database of the fourth release holds: a repo, a schedule in it, an item, a run that
/// went well with an artifact, a run that failed, the schedule's error, a configuration that
/// isn't active, the error that says so, and a token.
const FOURTH_RELEASE: &str = "
    INSERT INTO configurations (name, active, prompt) VALUES ('Mine', FALSE, 'Be brief.');
    INSERT INTO repos (path, url) VALUES ('~/git/rxg', 'https://git.example.com/rgnets/rxg');
    INSERT INTO schedules (name, category, max_items, hron, command, prompt) VALUES
      ('review', 'pull/merge requests', 5, 'every weekday at 06:00', 'claude -p',
       '{{ watchlist }}');
    INSERT INTO schedule_repos (schedule_id, repo_id) VALUES (1, 1);
    INSERT INTO watchlist_items (url, repo_id, category, requested) VALUES
      ('https://git.example.com/rgnets/rxg/-/merge_requests/1', 1, 'pull/merge requests', TRUE);
    INSERT INTO runs (name, repo, command, status, schedule_id, repo_id) VALUES
      ('review', '~/git/rxg', 'claude -p', 'ok', 1, 1),
      ('review', '~/git/rxg', 'claude -p', 'failed', 1, 1);
    INSERT INTO artifacts (run_id, name, url) VALUES (1, 'review', '');
    INSERT INTO errors (subject, message, run_id) VALUES
      ('schedule 1 in ~/git/rxg', 'Run 2 (review) failed: it broke', 2),
      ('configuration', 'No configuration is active, so nothing runs.', NULL);
    INSERT INTO tokens (name, digest, scope) VALUES ('duet', 'a', 'watchlist_items');";

/// What a database holds just before the update that names tasks, shaped like the box's: two
/// repos, schedules in both, a run in each status and one whose schedule is gone, scopes that
/// name the schedules and scopes that don't, errors of each subject, open and cleared, and a
/// row in each table that the update leaves alone.
const BEFORE_TASKS: &str = r#"
    INSERT INTO repos (path, url) VALUES
      ('~/git/m8r', 'https://github.com/example/m8r'),
      ('~/git/rxg', 'https://git.example.com/rgnets/rxg');
    INSERT INTO schedules (name, category, action, max_items, "when", enabled, command, prompt)
    VALUES
      ('review', 'pull/merge requests', 'review', 5,
       'every weekday at 06:00' || char(10) || 'every day at 18:00', TRUE, 'claude -p',
       '{{ m8r_prompt }} Review: {{ watchlist }}'),
      ('triage', 'issues', 'all', 0, 'every 12 hours from 00:00 to 23:59', FALSE,
       'claude -p --model opus', 'Triage.');
    INSERT INTO schedule_repos (schedule_id, repo_id) VALUES (1, 1), (1, 2), (2, 1), (2, 2);
    INSERT INTO runs (name, repo, command, status, schedule_id, repo_id) VALUES
      ('review', '~/git/m8r', 'claude -p', 'done', 1, 1),
      ('review', '~/git/rxg', 'claude -p', 'failed', 1, 2),
      ('triage', '~/git/m8r', 'claude -p --model opus', 'running', 2, 1),
      ('triage', '~/git/rxg', 'claude -p --model opus', 'queued', 2, 2),
      ('removed', '~/git/gone', 'cat', 'done', NULL, NULL);
    INSERT INTO tokens (name, digest, scope) VALUES
      ('duet', 'a', 'watchlist_items,repos,runs'),
      ('script', 'b', 'repos,schedules,runs'),
      ('only', 'c', 'schedules'),
      ('everything', 'd', 'all'),
      ('other words', 'e', 'schedules_kept,schedules,schedules,reschedules');
    INSERT INTO errors (subject, message, run_id, cleared_at) VALUES
      ('schedule 1 in ~/git/rxg', 'Run 2 (review) failed: it broke', 2, NULL),
      ('schedule 2 in ~/git/m8r', 'Run 3 (triage) failed: it broke', NULL, CURRENT_TIMESTAMP),
      ('schedules', 'There''s no schedule, so nothing runs. Add one.', NULL, CURRENT_TIMESTAMP),
      ('schedules', 'There''s no schedule, so nothing runs. Add one.', NULL, NULL),
      ('scheduler', 'The scheduler isn''t running.', NULL, NULL);
    INSERT INTO watchlist_items (url, repo_id, category, action) VALUES
      ('https://git.example.com/rgnets/rxg/-/merge_requests/1', 2, 'pull/merge requests', 'review');
    INSERT INTO dashboards (name) VALUES ('Reviews');
    INSERT INTO artifacts (name, html, dashboard_id) VALUES ('report', '<p>Fine.</p>', 1);
    INSERT INTO artifacts (name, url, run_id) VALUES ('comment', 'https://git.example.com/c', 1);
    INSERT INTO passkeys (name, credential_id, credential) VALUES ('laptop', 'id', '{}');
    INSERT INTO used_links (token_id, expires_at) VALUES ('once', CURRENT_TIMESTAMP);"#;

/// The ids in `table`, or an error if there's no such table.
async fn ids(db: &DatabaseConnection, table: &str) -> Result<usize, DbErr> {
    let all = Query::select()
        .column(Alias::new("id"))
        .from(Alias::new(table))
        .to_owned();
    Ok(db.query_all(&all).await?.len())
}

/// The first column of what `sql` reads, as text. For the names that the models don't know:
/// a table's or a column's at another release.
async fn texts(db: &DatabaseConnection, sql: &str) -> Vec<String> {
    let rows = db
        .query_all_raw(Statement::from_string(DbBackend::Sqlite, sql))
        .await
        .unwrap();
    rows.iter()
        .map(|row| row.try_get_by_index(0).unwrap())
        .collect()
}

/// What in the schema has `word` in its name or in its SQL: a table, a column, an index or a
/// constraint.
async fn named(db: &DatabaseConnection, word: &str) -> Vec<String> {
    let sql = format!(
        "SELECT sqlite_schema.name FROM sqlite_schema
         WHERE sqlite_schema.name LIKE '%{word}%' OR sqlite_schema.sql LIKE '%{word}%'"
    );
    texts(db, &sql).await
}

/// What `table` points at, and what happens to its row when that goes: `tasks task_id CASCADE`.
async fn references(db: &DatabaseConnection, table: &str) -> Vec<String> {
    let sql = format!(
        r#"SELECT list."table" || ' ' || list."from" || ' ' || list.on_delete
           FROM pragma_foreign_key_list('{table}') AS list ORDER BY 1"#
    );
    texts(db, &sql).await
}

#[tokio::test]
async fn an_update_keeps_everything_but_the_configurations_and_the_artifacts() {
    let db = empty("fourth-release").await;
    // The fourth release: m8r ran nothing until a configuration was active.
    Migrator::up(&db, Some(4)).await.unwrap();
    db.execute_unprepared(FOURTH_RELEASE).await.unwrap();

    Migrator::up(&db, None).await.unwrap();

    // The schedule with its repo, the watchlist, the history and the token are there. It's a
    // task now.
    let listed = tasks::Model::list(&db).await.unwrap();
    assert_eq!(listed.len(), 1);
    let (review, in_repos) = &listed[0];
    assert_eq!(
        (
            review.name.as_str(),
            review.max_items,
            in_repos[0].path.as_str()
        ),
        ("review", 5, "rxg")
    );
    // Its times are in the column that says what they are.
    assert_eq!(review.schedule, "every weekday at 06:00");
    // One that was there is enabled: it goes on as it did.
    assert!(review.enabled);
    assert_eq!(review.action, "all");
    let items = watchlist_items::Model::list(&db, Filter::default()).await;
    let items = items.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].0.action, "review");
    let history = runs::Model::recent(&db, 10).await.unwrap();
    assert_eq!((history[0].task_id, history[0].repo_id), (Some(1), Some(1)));
    // The run that went well is done, and the one that failed is as it was.
    let statuses: Vec<_> = history.iter().map(|run| run.status.as_str()).collect();
    assert_eq!(statuses, ["failed", "done"]);
    assert_eq!(tokens::Model::list(&db).await.unwrap().len(), 1);

    // The new artifacts table starts empty.
    assert_eq!(ids(&db, "artifacts").await.unwrap(), 0);
    // The configurations are gone, and the error that asked for one is over: the list keeps
    // it. The task's error stays.
    assert!(ids(&db, "configurations").await.is_err());
    let open = errors::Model::open(&db).await.unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].subject, "task 1 in rxg");
    let kept = errors::Model::list(&db, 10).await.unwrap();
    assert_eq!(kept.len(), 2);
    assert_eq!(kept[1].subject, "configuration");
    assert!(kept[1].cleared_at.is_some());

    // And the task runs with what's there.
    let queued = runs::Model::queue(&db, review, in_repos, "").await.unwrap();
    assert_eq!((queued[0].id, queued[0].status.as_str()), (3, "queued"));

    // Go back to just before the rename of the run status. The runs have the columns of that
    // release there, so the model can't read them.
    Migrator::down(&db, Some(6)).await.unwrap();
    assert_eq!(
        texts(&db, "SELECT runs.status FROM runs WHERE runs.id = 1").await,
        ["ok"]
    );
    let back = Migrator::down(&db, Some(1)).await;
    assert!(back
        .unwrap_err()
        .to_string()
        .contains("can't be taken back"));
}

#[tokio::test]
async fn a_tasks_prompt_gets_what_the_active_configuration_held() {
    // What the configuration held, whether it was the active one, and what a run gets after
    // the update: what it got before it.
    let marks = "Use {{ braces }}, {% tags %} and {# notes #}.";
    for (name, held, active, gets) in [
        // The box's own case: m8r wanted a configuration, and this one said nothing.
        ("blank", "", true, ""),
        ("text", "Be brief.\n", true, "Be brief."),
        // It was plain text, whatever marks it had.
        ("marks", marks, true, marks),
        ("not-active", "Be brief.", false, ""),
    ] {
        let db = empty(&format!("held-{name}")).await;
        Migrator::up(&db, Some(4)).await.unwrap();
        let insert = |sql: &'static str, values: Vec<sea_orm::Value>| {
            db.execute_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                sql,
                values,
            ))
        };
        insert(
            "INSERT INTO configurations (name, active, prompt) VALUES ('Mine', ?, ?)",
            vec![active.into(), held.into()],
        )
        .await
        .unwrap();
        // One schedule names the configuration's prompt, as a form sends it and without the
        // spaces. One doesn't name it.
        for (schedule, prompt) in [
            (
                "names it",
                "Before.\r\n{{ config_prompt }}\r\nAfter. [{{config_prompt}}]",
            ),
            ("other", "{{ watchlist }}"),
        ] {
            insert(
                "INSERT INTO schedules (name, hron, command, prompt)
                 VALUES (?, 'every day at 9:00', 'cat', ?)",
                vec![schedule.into(), prompt.into()],
            )
            .await
            .unwrap();
        }

        Migrator::up(&db, None).await.unwrap();

        let listed = tasks::Model::list(&db).await.unwrap();
        let compiled = Context::default().compile(&listed[0].0.prompt);
        assert_eq!(
            compiled.unwrap(),
            format!("Before.\r\n{gets}\r\nAfter. [{gets}]"),
            "{name}: {}",
            listed[0].0.prompt
        );
        assert_eq!(listed[1].0.prompt, "{{ watchlist }}", "{name}");
    }
}

#[tokio::test]
async fn a_migration_runs_on_connections_that_know_the_schema_from_before() {
    // The app's pool has several connections, and each keeps the schema that it read last.
    // SQLite takes a quoted name that it doesn't know for text, so a query after a migration
    // must not go wrong on a connection that hasn't seen the change.
    let dir = std::env::current_dir().unwrap().join("target/test-data");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("several-connections.sqlite");
    let _ = fs::remove_file(&file);
    let mut options = sea_orm::ConnectOptions::new(format!("sqlite://{}?mode=rwc", file.display()));
    options.min_connections(3).max_connections(3);
    let db = Database::connect(options).await.unwrap();
    Migrator::up(&db, Some(4)).await.unwrap();
    db.execute_unprepared(FOURTH_RELEASE).await.unwrap();
    // Every connection reads the schema as it is now.
    let look = || async {
        for table in ["configurations", "artifacts", "schedules", "runs", "errors"] {
            ids(&db, table).await.unwrap();
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    for _ in 0..3 {
        tokio::join!(look(), look(), look());
    }

    Migrator::up(&db, None).await.unwrap();

    // Whichever connection answers, it reads what the migration made.
    let read = || async {
        assert!(ids(&db, "configurations").await.is_err());
        assert_eq!(ids(&db, "artifacts").await.unwrap(), 0);
        assert_eq!(tasks::Model::list(&db).await.unwrap().len(), 1);
        let history = runs::Model::recent(&db, 10).await.unwrap();
        assert_eq!(history[0].name, "review");
        assert_eq!(errors::Model::open(&db).await.unwrap().len(), 1);
    };
    for _ in 0..3 {
        tokio::join!(read(), read(), read());
    }
}

#[tokio::test]
async fn a_migration_that_fails_changes_nothing() {
    let db = empty("fails").await;
    Migrator::up(&db, Some(4)).await.unwrap();
    db.execute_unprepared(FOURTH_RELEASE).await.unwrap();
    // Something is in the way of a late step: no error can be cleared.
    db.execute_unprepared(
        "CREATE TRIGGER in_the_way BEFORE UPDATE ON errors
         BEGIN SELECT RAISE(ABORT, 'in the way'); END",
    )
    .await
    .unwrap();

    assert!(Migrator::up(&db, None).await.is_err());

    // The database is still the fourth release's, whole: the m8r that runs goes on with it.
    assert_eq!(ids(&db, "configurations").await.unwrap(), 1);
    assert_eq!(errors::Model::open(&db).await.unwrap().len(), 2);

    // With that out of the way, the same migration goes through.
    db.execute_unprepared("DROP TRIGGER in_the_way")
        .await
        .unwrap();
    Migrator::up(&db, None).await.unwrap();
    assert!(ids(&db, "configurations").await.is_err());
    assert_eq!(errors::Model::open(&db).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_new_database_starts_with_no_repos() {
    let db = empty("new").await;
    Migrator::up(&db, None).await.unwrap();

    assert!(repos::Model::list(&db).await.unwrap().is_empty());
    assert!(tasks::Model::list(&db).await.unwrap().is_empty());
    // The settings record is there from the start: one row, which says nothing yet.
    let settings = record::Model::get(&db).await.unwrap();
    assert_eq!(
        (
            settings.username.as_str(),
            settings.dotfiles_repo.as_str(),
            settings.repos_dir.as_str(),
            settings.ssh_public_key.as_str(),
            settings.ssh_private_key.as_str(),
            settings.fqdn.as_str(),
            settings.memory_limit_gb,
        ),
        ("", "", "~/git", "", "", "", None)
    );
    assert_eq!(ids(&db, "settings").await.unwrap(), 1);
    // A migration that can't be taken back says so.
    let back = Migrator::down(&db, Some(7)).await;
    assert!(back
        .unwrap_err()
        .to_string()
        .contains("can't be taken back"));
}

#[tokio::test]
async fn the_schema_file_is_what_the_migrations_make() {
    let made = schema::sql().await.unwrap();
    let file = fs::read_to_string(schema::FILE).unwrap();
    assert!(
        file == made,
        "{} is behind the migrations. `cargo loco db migrate` writes it. They make:\n{made}",
        schema::FILE
    );
    // m8r's tables, and not what SQLite and the migrator keep for themselves.
    assert!(made.contains("\nCREATE TABLE \"watchlist_items\" (\n  \"created_at\" "));
    assert!(!made.contains("sqlite_sequence"));
    assert!(!made.contains("seaql_migrations"));
}

#[tokio::test]
async fn the_schema_is_laid_out_to_read() {
    let db = empty("laid-out").await;
    // SQL as a migration may write it by hand: lines broken anywhere, and commas in quotes and
    // in parentheses, which split nothing.
    db.execute_unprepared(
        "CREATE TABLE b (id integer PRIMARY KEY AUTOINCREMENT,
           kind varchar   NOT NULL DEFAULT 'a, (b)', amount decimal(10, 2),
           a_id integer , CHECK (kind IN ('a, (b)', 'it''s')),
           FOREIGN KEY (a_id, kind) REFERENCES a (id, kind)
             ON DELETE CASCADE);
         CREATE TABLE a (id integer, kind varchar, PRIMARY KEY (id, kind)) WITHOUT ROWID;
         CREATE INDEX b_kind ON b (kind, amount);
         CREATE UNIQUE INDEX b_amount ON b (amount) WHERE amount > 0;
         CREATE TABLE c (id integer, -- A comment ends with its line.\n  name varchar);",
    )
    .await
    .unwrap();

    // The tables by name, each with its indexes. The one with a comment is as it was written.
    assert_eq!(
        schema::of(&db).await.unwrap(),
        r"
CREATE TABLE a (
  id integer,
  kind varchar,
  PRIMARY KEY (id, kind)
) WITHOUT ROWID;

CREATE TABLE b (
  id integer PRIMARY KEY AUTOINCREMENT,
  kind varchar NOT NULL DEFAULT 'a, (b)',
  amount decimal(10, 2),
  a_id integer,
  CHECK (kind IN ('a, (b)', 'it''s')),
  FOREIGN KEY (a_id, kind) REFERENCES a (id, kind) ON DELETE CASCADE
);
CREATE UNIQUE INDEX b_amount ON b (amount) WHERE amount > 0;
CREATE INDEX b_kind ON b (kind, amount);

CREATE TABLE c (id integer, -- A comment ends with its line.
  name varchar);
"
    );
}

#[tokio::test]
async fn the_schema_file_is_written_when_it_says_something_else() {
    let dir = std::env::current_dir().unwrap().join("target/test-data");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("schema.sql");
    let _ = fs::remove_file(&file);

    schema::write(&file).await.unwrap();
    let made = schema::sql().await.unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), made);

    // It's left alone while it says the same, so nothing that watches the source restarts.
    let long_ago = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    let held = fs::File::options().write(true).open(&file).unwrap();
    held.set_modified(long_ago).unwrap();
    drop(held);
    schema::write(&file).await.unwrap();
    assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), long_ago);

    fs::write(&file, "-- An older schema.\n").unwrap();
    schema::write(&file).await.unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), made);

    // And an error says which file it is.
    let nowhere = dir.join("no-such-directory/schema.sql");
    let err = schema::write(&nowhere).await.unwrap_err().to_string();
    assert!(
        err.contains("no-such-directory/schema.sql can't be written"),
        "{err}"
    );
}

#[tokio::test]
async fn development_alone_keeps_the_schema_file() {
    // m8r itself, as `cargo loco db migrate` runs it, in a directory of its own.
    let root = std::env::current_dir().unwrap();
    let dir = root.join("target/test-data/schema-kept");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("migration")).unwrap();
    let file = dir.join(schema::FILE);
    let migrate = |environment: &'static str| {
        let database = format!("sqlite://{}/{environment}.sqlite?mode=rwc", dir.display());
        tokio::process::Command::new(env!("CARGO_BIN_EXE_m8r-cli"))
            .args(["db", "migrate"])
            .current_dir(&dir)
            .env("LOCO_ENV", environment)
            .env("LOCO_CONFIG_FOLDER", root.join("config"))
            .env("DATABASE_URL", database)
            // What production's settings have no default for.
            .env("HOST", "http://localhost:5150")
            .env("M8R_SECRET", "not-a-secret-".repeat(8))
            .env("M8R_DATA", &dir)
            .output()
    };

    // Production runs from an image, where the file has no place. A test leaves the file to
    // you.
    for environment in ["production", "test"] {
        let ran = migrate(environment).await.unwrap();
        let said = String::from_utf8_lossy(&ran.stderr);
        assert!(ran.status.success(), "{environment}: {said}");
        assert!(
            dir.join(format!("{environment}.sqlite")).exists(),
            "{environment} migrated nothing: {said}"
        );
        assert!(!file.exists(), "{environment} wrote the schema");
    }

    let ran = migrate("development").await.unwrap();
    let said = String::from_utf8_lossy(&ran.stderr);
    assert!(ran.status.success(), "{said}");
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        schema::sql().await.unwrap()
    );
}

#[tokio::test]
async fn actions_keep_requested_work_and_default_to_done() {
    let db = empty("watchlist-actions").await;
    Migrator::up(&db, Some(9)).await.unwrap();
    db.execute_unprepared(
        "INSERT INTO repos (path, url) VALUES ('/r', 'https://github.com/o/r');
         INSERT INTO watchlist_items (url, repo_id, category, note, requested) VALUES
          ('https://github.com/o/r/issues/1', 1, 'issues', 'Keep me', TRUE),
          ('https://github.com/o/r/pull/2', 1, 'pull/merge requests', '', TRUE),
          ('https://github.com/o/r/issues/3', 1, 'issues', '', FALSE);",
    )
    .await
    .unwrap();
    Migrator::up(&db, None).await.unwrap();
    db.execute_unprepared(
        "INSERT INTO watchlist_items (url, repo_id, category)
            VALUES ('https://github.com/o/r/pull/4', 1, 'pull/merge requests');",
    )
    .await
    .unwrap();
    let items = watchlist_items::Entity::find()
        .order_by_asc(watchlist_items::Column::Id)
        .all(&db)
        .await
        .unwrap();
    let actions: Vec<_> = items.iter().map(|row| row.action.as_str()).collect();
    assert_eq!(actions, ["triage", "review", "", ""]);
    assert_eq!(items[0].note, "Keep me");
    Migrator::down(&db, Some(5)).await.unwrap();
    Migrator::up(&db, None).await.unwrap();
    assert_eq!(
        watchlist_items::Model::find(&db, 1).await.unwrap().0.action,
        "triage"
    );
}

/// What a database of the release before tasks holds, by the names of that release, a line to
/// a row: the schedules, where they run, the runs, the scopes and the subjects.
async fn as_schedules(db: &DatabaseConnection) -> Vec<String> {
    texts(
        db,
        r#"SELECT 'schedule ' || schedules.id || ' ' || schedules.name || ' ' || schedules.category
               || ' ' || schedules.action || ' ' || schedules.max_items || ' ' || schedules."when"
               || ' ' || schedules.enabled || ' ' || schedules.command || ' ' || schedules.prompt
             FROM schedules
           UNION ALL
           SELECT 'in ' || schedule_repos.schedule_id || ' ' || schedule_repos.repo_id
             FROM schedule_repos
           UNION ALL
           SELECT 'run ' || runs.id || ' ' || runs.status || ' ' || coalesce(runs.schedule_id, '-')
             FROM runs
           UNION ALL SELECT 'scope ' || tokens.id || ' ' || tokens.scope FROM tokens
           UNION ALL SELECT 'subject ' || errors.id || ' ' || errors.subject FROM errors
           ORDER BY 1"#,
    )
    .await
}

/// `db` holds what `BEFORE_TASKS` put there, under the names of now, as the models read it.
async fn assert_it_holds_the_tasks(db: &DatabaseConnection) {
    let listed = tasks::Model::list(db).await.unwrap();
    let read: Vec<_> = listed
        .iter()
        .map(|(task, repos)| {
            (
                (task.id, task.name.as_str(), task.enabled),
                (task.category.as_str(), task.action.as_str(), task.max_items),
                (
                    task.schedule.as_str(),
                    task.command.as_str(),
                    task.prompt.as_str(),
                ),
                repos.iter().map(|repo| repo.path.as_str()).collect(),
            )
        })
        .collect();
    // A repo's path is from the repos dir, which is where the clones were.
    let both = vec!["m8r", "rxg"];
    assert_eq!(
        read,
        [
            (
                (1, "review", true),
                ("pull/merge requests", "review", 5),
                (
                    "every weekday at 06:00\nevery day at 18:00",
                    "claude -p",
                    "{{ m8r_prompt }} Review: {{ watchlist }}"
                ),
                both.clone(),
            ),
            (
                (2, "triage", false),
                ("issues", "all", 0),
                (
                    "every 12 hours from 00:00 to 23:59",
                    "claude -p --model opus",
                    "Triage."
                ),
                both,
            ),
        ]
    );
    // m8r reads their times as before: the one that's on has a next time.
    let now = jiff::Zoned::now();
    assert!(listed[0].0.next(&now).is_some());
    assert!(listed[1].0.next(&now).is_none());

    // Each run has its task, and the one whose schedule was gone has none.
    let history = runs::Model::recent(db, 10).await.unwrap();
    let read: Vec<_> = history
        .iter()
        .map(|run| (run.id, run.status.as_str(), run.task_id, run.repo_id))
        .collect();
    assert_eq!(
        read,
        [
            (5, "done", None, None),
            (4, "queued", Some(2), Some(2)),
            (3, "running", Some(2), Some(1)),
            (2, "failed", Some(1), Some(2)),
            (1, "done", Some(1), Some(1)),
        ]
    );

    // A scope names the tasks where it named the schedules. Only the whole name is the
    // resource, so another word that holds it stays.
    let kept = tokens::Entity::find().order_by_asc(tokens::Column::Id);
    let scopes: Vec<String> = kept
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|token| token.scope)
        .collect();
    assert_eq!(
        scopes,
        [
            "watchlist_items,repos,runs",
            "repos,tasks,runs",
            "tasks",
            "all",
            "schedules_kept,tasks,tasks,reschedules",
        ]
    );
    assert!(tokens::covers(&scopes[1], "tasks"));

    // The errors have the subjects that m8r raises and clears now, open or cleared as they
    // were. The scheduler's is another word.
    let kept = errors::Entity::find().order_by_asc(errors::Column::Id);
    let read: Vec<_> = kept
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|error| (error.subject, error.cleared_at.is_none(), error.run_id))
        .collect();
    assert_eq!(
        read,
        [
            (errors::task(1, "rxg"), true, Some(2)),
            (errors::task(2, "m8r"), false, None),
            (errors::TASKS.to_string(), false, None),
            (errors::TASKS.to_string(), true, None),
            (errors::SCHEDULER.to_string(), true, None),
        ]
    );

    // The other tables are as they were.
    for (table, rows) in [
        ("repos", 2),
        ("watchlist_items", 1),
        ("dashboards", 1),
        ("artifacts", 2),
        ("passkeys", 1),
    ] {
        assert_eq!(ids(db, table).await.unwrap(), rows, "{table}");
    }
    // But the used access links: no link gets in any more, so their table is gone.
    assert!(ids(db, "used_links").await.is_err());

    // Nothing in the schema has the old name, and what points at a task does what it did
    // when the task goes.
    assert_eq!(named(db, "schedules").await, [""; 0]);
    assert_eq!(named(db, "schedule_repos").await, [""; 0]);
    assert_eq!(named(db, "schedule_id").await, [""; 0]);
    assert_eq!(
        references(db, "runs").await,
        ["repos repo_id SET NULL", "tasks task_id SET NULL"]
    );
    assert_eq!(
        references(db, "task_repos").await,
        ["repos repo_id RESTRICT", "tasks task_id CASCADE"]
    );
}

#[tokio::test]
async fn schedules_become_tasks_and_every_row_stays() {
    let db = empty("before-tasks").await;
    // The release before tasks: eleven migrations, and its tables say `schedules`.
    Migrator::up(&db, Some(11)).await.unwrap();
    db.execute_unprepared(BEFORE_TASKS).await.unwrap();
    let before = as_schedules(&db).await;
    assert_eq!(before.len(), 2 + 4 + 5 + 5 + 5);

    // Something is in the way of a late step: no error's subject can change. The update then
    // changes nothing, so the tables that it renames first keep their names.
    db.execute_unprepared(
        "CREATE TRIGGER in_the_way BEFORE UPDATE ON errors
         BEGIN SELECT RAISE(ABORT, 'in the way'); END",
    )
    .await
    .unwrap();
    assert!(Migrator::up(&db, None).await.is_err());
    assert_eq!(as_schedules(&db).await, before);
    db.execute_unprepared("DROP TRIGGER in_the_way")
        .await
        .unwrap();

    Migrator::up(&db, None).await.unwrap();
    assert_it_holds_the_tasks(&db).await;

    // Back: every row has its old names, its old scope and its old subject again.
    Migrator::down(&db, Some(3)).await.unwrap();
    assert_eq!(as_schedules(&db).await, before);
    assert_eq!(named(&db, "task").await, [""; 0]);
    assert_eq!(
        references(&db, "runs").await,
        ["repos repo_id SET NULL", "schedules schedule_id SET NULL"]
    );
    assert_eq!(
        references(&db, "schedule_repos").await,
        ["repos repo_id RESTRICT", "schedules schedule_id CASCADE"]
    );

    // And forward again.
    Migrator::up(&db, None).await.unwrap();
    assert_it_holds_the_tasks(&db).await;

    // A repo stays while a task runs in it.
    let gone = db.execute_unprepared("DELETE FROM repos WHERE repos.id = 1");
    assert!(gone.await.is_err());
    // A task that goes takes its rows in `task_repos` and its queued run with it. Its other
    // runs stay, without it.
    tasks::Model::remove(&db, 2).await.unwrap().unwrap();
    assert_eq!(task_repos::Entity::find().count(&db).await.unwrap(), 2);
    assert!(runs::Model::find(&db, 4).await.is_err());
    assert_eq!(runs::Model::find(&db, 3).await.unwrap().task_id, None);
    // A new task's id goes on from the schedules': a removed one's isn't used again. And a
    // task has no times unless it's given some.
    db.execute_unprepared("INSERT INTO tasks (name) VALUES ('bare')")
        .await
        .unwrap();
    let (bare, in_repos) = tasks::Model::find(&db, 3).await.unwrap();
    assert_eq!((bare.name.as_str(), bare.schedule.as_str()), ("bare", ""));
    assert!(in_repos.is_empty());
}

/// What a database holds just before a repo's path is one from the repos dir: repos whose
/// paths are written in each way, runs in them and one whose repo is gone, and errors about
/// them, open and cleared. Repo 7 gets the path that repo 8 has, and error 8 the subject that
/// error 9 has. Errors 10 and 11 are about one clone, and so are 12 and 13. The directories
/// of repos 13 and 14 have a space first in their names. Repos 15 and 16 have one slash more
/// after `~`, which made full paths of them.
const BEFORE_REPOS_DIR: &str = r#"
    INSERT INTO repos (path, url) VALUES
      ('~/git/rgnets/rxg', 'https://git.example.com/rgnets/rxg'),
      ('~/git/rgnets/infrastructure', 'https://git.example.com/rgnets/infrastructure'),
      ('git/group/project', ''),
      ('~/elsewhere/clone', ''),
      ('bare/clone', ''),
      ('/srv/full', ''),
      ('~/git/git/x', ''),
      ('git/x', ''),
      ('~/git', ''),
      ('~other/x', ''),
      ('~/git//double', ''),
      ('~/git/~x', ''),
      ('~/git/ spaced', ''),
      ('git/ spaced too', ''),
      ('~//srv/twice', ''),
      ('~//git/thrice', '');
    INSERT INTO schedules (name, category, action, max_items, "when", enabled, command, prompt)
    VALUES
      ('review', '', 'all', 0, 'every day at 06:00', TRUE, 'cat', ''),
      ('triage', '', 'all', 0, 'every day at 07:00', TRUE, 'cat', '');
    INSERT INTO schedule_repos (schedule_id, repo_id) VALUES (1, 1), (1, 3), (2, 5), (2, 8);
    INSERT INTO runs (name, repo, command, status, schedule_id, repo_id) VALUES
      ('review', '~/git/rgnets/rxg', 'cat', 'done', 1, 1),
      ('review', 'git/group/project', 'cat', 'failed', 1, 3),
      ('triage', 'bare/clone', 'cat', 'done', 2, 5),
      ('triage', 'git/x', 'cat', 'queued', 2, 8),
      ('triage', '/srv/full', 'cat', 'done', NULL, 6),
      ('removed', '~/git/gone', 'cat', 'done', NULL, NULL);
    INSERT INTO errors (subject, message, cleared_at) VALUES
      ('repo ~/git/rgnets/rxg', 'The clone wasn''t there.', CURRENT_TIMESTAMP),
      ('repo ~/git/rgnets/rxg', 'The clone wasn''t there again.', CURRENT_TIMESTAMP),
      ('repo ~/git/rgnets/rxg', 'The clone isn''t there.', NULL),
      ('schedule 1 in ~/git/rgnets/rxg', 'Run 1 (review) failed.', NULL),
      ('schedule 2 in git/group/project', 'Run 2 (triage) failed.', CURRENT_TIMESTAMP),
      ('repo bare/clone', 'The clone isn''t there.', NULL),
      ('repo /srv/full', 'The clone isn''t there.', NULL),
      ('repo ~/git/git/x', 'The clone isn''t there.', NULL),
      ('repo git/x', 'The clone isn''t there.', NULL),
      ('repo git/group/project', 'The older one.', NULL),
      ('repo ~/git/group/project', 'The newer one.', NULL),
      ('schedule 1 in git/group/project', 'The older one.', NULL),
      ('schedule 1 in ~/git/group/project', 'The newer one.', NULL),
      ('scheduler', 'The scheduler isn''t running.', NULL),
      ('gh', 'm8r finds no such command.', NULL),
      ('repository ~/git/rxg', 'Another word.', NULL),
      ('schedule one in ~/git/rxg', 'No id.', NULL);"#;

/// The directory of a repo's path before the repos dir: a path was from the home.
fn dir_from_home(path: &str, home: &Path) -> PathBuf {
    let inside = path
        .strip_prefix("~/")
        .or_else(|| (path == "~").then_some(""))
        .unwrap_or(path);
    home.join(inside)
}

/// The repos' paths, in the order of their ids.
async fn paths(db: &DatabaseConnection) -> Vec<String> {
    texts(db, "SELECT repos.path FROM repos ORDER BY repos.id").await
}

/// Each error's subject, with `open` or `cleared`, in the order of their ids.
async fn subjects(db: &DatabaseConnection) -> Vec<String> {
    texts(
        db,
        "SELECT errors.subject || CASE WHEN errors.cleared_at IS NULL THEN ' (open)'
                                       ELSE ' (cleared)' END
           FROM errors ORDER BY errors.id",
    )
    .await
}

#[tokio::test]
async fn a_repos_path_is_from_the_repos_dir_and_its_clone_is_where_it_was() {
    let db = empty("before-repos-dir").await;
    Migrator::up(&db, Some(11)).await.unwrap();
    db.execute_unprepared(BEFORE_REPOS_DIR).await.unwrap();
    let home = Path::new("/home/m8r");
    let held = paths(&db).await;
    let were: Vec<PathBuf> = held.iter().map(|path| dir_from_home(path, home)).collect();

    Migrator::up(&db, None).await.unwrap();

    // What was in `~/git` is written from there. Another path from the home says so, and a
    // path that said its whole place stays.
    let from_repos_dir = [
        "rgnets/rxg",
        "rgnets/infrastructure",
        "group/project",
        "~/elsewhere/clone",
        "~/bare/clone",
        "/srv/full",
        "git/x",
        "x",
        "~/git",
        "~other/x",
        "double",
        "~/git/~x",
        // A name's own first space isn't a space around a path: the path says it whole.
        "~/git/ spaced",
        "~/git/ spaced too",
        // What followed `~/` was a full path, and that was the clone. It isn't in the home.
        "/srv/twice",
        "/git/thrice",
    ];
    assert_eq!(paths(&db).await, from_repos_dir);
    // Every repo's clone is in the directory where it was.
    let settings = record::Model::get(&db).await.unwrap();
    assert_eq!(settings.repos_dir, "~/git");
    // The record has no name for m8r and no memory limit: the first start that manages the
    // account gives it the name, and no limit is 62.5% of the system's memory.
    assert_eq!(
        (settings.fqdn.as_str(), settings.memory_limit_gb),
        ("", None)
    );
    for (limit, taken) in [("0", false), ("-8", false), ("8", true), ("NULL", true)] {
        let set = format!("UPDATE settings SET memory_limit_gb = {limit}");
        assert_eq!(db.execute_unprepared(&set).await.is_ok(), taken, "{limit}");
    }
    let are = |paths: Vec<String>| -> Vec<PathBuf> {
        let dir = |path: &String| record::dir_of(&settings.repos_dir, path, home);
        paths.iter().map(dir).collect()
    };
    assert_eq!(are(paths(&db).await), were);
    assert_eq!(were[0], Path::new("/home/m8r/git/rgnets/rxg"));
    assert_eq!(were[4], Path::new("/home/m8r/bare/clone"));
    assert_eq!(were[6], Path::new("/home/m8r/git/git/x"));
    assert_eq!(were[14], Path::new("/srv/twice"));
    // The models read them, and a task has its repos.
    let listed = tasks::Model::list(&db).await.unwrap();
    let in_repos: Vec<Vec<&str>> = listed
        .iter()
        .map(|(_, repos)| repos.iter().map(|repo| repo.path.as_str()).collect())
        .collect();
    assert_eq!(
        in_repos,
        [["group/project", "rgnets/rxg"], ["x", "~/bare/clone"]]
    );

    // A run names its repo as the repo does now, and so does the run of a repo that's gone.
    let of_runs = "SELECT runs.repo FROM runs ORDER BY runs.id";
    assert_eq!(
        texts(&db, of_runs).await,
        [
            "rgnets/rxg",
            "group/project",
            "~/bare/clone",
            "x",
            "/srv/full",
            "gone"
        ]
    );
    let other = "SELECT runs.repo FROM runs JOIN repos ON repos.id = runs.repo_id
                  WHERE runs.repo <> repos.path";
    assert_eq!(texts(&db, other).await, [""; 0]);

    // So does an error's subject, open or cleared. Two open errors about one clone have one
    // subject now, which has one open error: the newer one. Another subject stays.
    let about_repos_dir = [
        "repo rgnets/rxg (cleared)",
        "repo rgnets/rxg (cleared)",
        "repo rgnets/rxg (open)",
        "task 1 in rgnets/rxg (open)",
        "task 2 in group/project (cleared)",
        "repo ~/bare/clone (open)",
        "repo /srv/full (open)",
        "repo git/x (open)",
        "repo x (open)",
        "repo group/project (cleared)",
        "repo group/project (open)",
        "task 1 in group/project (cleared)",
        "task 1 in group/project (open)",
        "scheduler (open)",
        "gh (open)",
        "repository ~/git/rxg (open)",
        "task one in ~/git/rxg (open)",
    ];
    assert_eq!(subjects(&db).await, about_repos_dir);
    // The error that the migration cleared is one that m8r reads as cleared.
    let over = errors::Entity::find_by_id(10).one(&db).await.unwrap();
    assert!(over.unwrap().cleared_at.is_some());
    // m8r raises and clears them by the subjects that they have now.
    assert_eq!(
        about_repos_dir[2],
        format!("{} (open)", errors::repo("rgnets/rxg"))
    );
    assert_eq!(
        about_repos_dir[3],
        format!("{} (open)", errors::task(1, "rgnets/rxg"))
    );
    errors::Model::clear_repo(&db, "rgnets/rxg").await.unwrap();
    let open = errors::Model::open(&db).await.unwrap();
    let cleared = |subject: &str| !open.iter().any(|error| error.subject == subject);
    assert!(cleared("repo rgnets/rxg") && cleared("task 1 in rgnets/rxg"));
    assert!(!cleared("task 1 in group/project"));

    // Back: a path is from the home again, or says its whole place, and it's the same
    // directory. The record goes.
    Migrator::down(&db, Some(3)).await.unwrap();
    let back = paths(&db).await;
    assert_eq!(
        back,
        [
            "~/git/rgnets/rxg",
            "~/git/rgnets/infrastructure",
            "~/git/group/project",
            "~/elsewhere/clone",
            "~/bare/clone",
            "/srv/full",
            "~/git/git/x",
            "~/git/x",
            "~/git",
            "~other/x",
            "~/git/double",
            "~/git/~x",
            "~/git/ spaced",
            "~/git/ spaced too",
            "/srv/twice",
            "/git/thrice",
        ]
    );
    let back: Vec<PathBuf> = back.iter().map(|path| dir_from_home(path, home)).collect();
    assert_eq!(back, were);
    assert!(ids(&db, "settings").await.is_err());
    assert_eq!(
        texts(&db, of_runs).await,
        [
            "~/git/rgnets/rxg",
            "~/git/group/project",
            "~/bare/clone",
            "~/git/x",
            "/srv/full",
            "~/git/gone"
        ]
    );
    assert_eq!(
        subjects(&db).await,
        [
            "repo ~/git/rgnets/rxg (cleared)",
            "repo ~/git/rgnets/rxg (cleared)",
            "repo ~/git/rgnets/rxg (cleared)",
            "schedule 1 in ~/git/rgnets/rxg (cleared)",
            "schedule 2 in ~/git/group/project (cleared)",
            "repo ~/bare/clone (open)",
            "repo /srv/full (open)",
            "repo ~/git/git/x (open)",
            "repo ~/git/x (open)",
            "repo ~/git/group/project (cleared)",
            "repo ~/git/group/project (open)",
            "schedule 1 in ~/git/group/project (cleared)",
            "schedule 1 in ~/git/group/project (open)",
            "scheduler (open)",
            "gh (open)",
            "repository ~/git/rxg (open)",
            "schedule one in ~/git/rxg (open)",
        ]
    );

    // And forward again: the same paths, and the record is new.
    Migrator::up(&db, None).await.unwrap();
    assert_eq!(paths(&db).await, from_repos_dir);
    assert_eq!(are(paths(&db).await), were);
    assert_eq!(record::Model::get(&db).await.unwrap().repos_dir, "~/git");
}

#[tokio::test]
async fn going_back_writes_a_path_from_where_the_repos_dir_is() {
    let db = empty("repos-dir-moved").await;
    Migrator::up(&db, Some(11)).await.unwrap();
    db.execute_unprepared(
        "INSERT INTO repos (path, url) VALUES ('~/git/rgnets/rxg', ''), ('~/elsewhere/clone', '');
         INSERT INTO runs (name, repo, command, status) VALUES ('review', '~/git/rgnets/rxg', 'cat', 'done');
         INSERT INTO errors (subject, message) VALUES ('repo ~/git/rgnets/rxg', 'The clone isn''t there.');",
    )
    .await
    .unwrap();
    Migrator::up(&db, None).await.unwrap();
    assert_eq!(paths(&db).await, ["rgnets/rxg", "~/elsewhere/clone"]);

    // The clones moved, and the record says where they are.
    let moved = record::Model::keep_repos_in(&db, "/srv/clones/").await;
    moved.unwrap().unwrap();

    Migrator::down(&db, Some(3)).await.unwrap();
    assert_eq!(
        paths(&db).await,
        ["/srv/clones/rgnets/rxg", "~/elsewhere/clone"]
    );
    assert_eq!(
        texts(&db, "SELECT runs.repo FROM runs").await,
        ["/srv/clones/rgnets/rxg"]
    );
    assert_eq!(subjects(&db).await, ["repo /srv/clones/rgnets/rxg (open)"]);
}

#[tokio::test]
async fn going_back_keeps_a_clone_in_the_home_whose_place_has_one_slash_more() {
    let db = empty("repos-dir-one-slash-more").await;
    Migrator::up(&db, None).await.unwrap();
    // Two repos as this release holds them: one from the repos dir, and one that says its
    // whole place. Each place has one slash more after `~`, and is in the home all the same.
    db.execute_unprepared(
        "INSERT INTO repos (path, url) VALUES ('group/project', ''), ('~//elsewhere/clone', '')",
    )
    .await
    .unwrap();
    let moved = record::Model::keep_repos_in(&db, "~//srv/clones").await;
    moved.unwrap().unwrap();
    let repos_dir = record::Model::get(&db).await.unwrap().repos_dir;
    let home = Path::new("/home/m8r");
    let now: Vec<PathBuf> = paths(&db)
        .await
        .iter()
        .map(|path| record::dir_of(&repos_dir, path, home))
        .collect();
    assert_eq!(
        now,
        [
            home.join("srv/clones/group/project"),
            home.join("elsewhere/clone")
        ]
    );

    Migrator::down(&db, Some(3)).await.unwrap();
    // The release before takes what follows `~/` as it is, so one more slash there is a
    // full path, out of the home. Each path is written with one, and names the directory
    // that it did.
    let back = paths(&db).await;
    assert_eq!(back, ["~/srv/clones/group/project", "~/elsewhere/clone"]);
    let before: Vec<PathBuf> = back.iter().map(|path| dir_from_home(path, home)).collect();
    assert_eq!(before, now);
}

#[tokio::test]
async fn two_repos_that_are_one_clone_stop_the_update() {
    let db = empty("one-clone-twice").await;
    Migrator::up(&db, Some(11)).await.unwrap();
    // No form saves this: the two paths name one directory.
    db.execute_unprepared(
        "INSERT INTO repos (path, url) VALUES ('~/git/rxg', ''), ('~/git/m8r', ''), ('git/rxg', '')",
    )
    .await
    .unwrap();

    let stopped = Migrator::up(&db, None).await.unwrap_err().to_string();
    assert!(
        stopped.contains(
            "The repos \"~/git/rxg\" and \"git/rxg\" are one clone, and a clone is one repo. \
             Remove one of them, and then update again."
        ),
        "{stopped}"
    );
    // Nothing changed: the tables have the names from before, and the paths are as they were.
    assert_eq!(ids(&db, "schedules").await.unwrap(), 0);
    assert!(ids(&db, "settings").await.is_err());
    assert_eq!(paths(&db).await, ["~/git/rxg", "~/git/m8r", "git/rxg"]);

    // With one of them gone, the update goes through.
    db.execute_unprepared("DELETE FROM repos WHERE repos.id = 3")
        .await
        .unwrap();
    Migrator::up(&db, None).await.unwrap();
    assert_eq!(paths(&db).await, ["rxg", "m8r"]);
}

/// As many runs as the box has, for the task that `BEFORE_TASKS` made first, by the names of
/// the release before tasks. Each has a text of its own in `prompt`, which is what its
/// command got, and in `output`. A text has more than one line, a quote, and a template's
/// braces.
const RUNS_ON_THE_BOX: &str = r#"
    WITH RECURSIVE numbers(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM numbers WHERE n < 1150)
    INSERT INTO runs (name, repo, command, status, schedule_id, repo_id, prompt, output)
    SELECT 'review', '~/git/m8r', 'claude -p', 'done', 1, 1,
           'You are running in m8r.' || char(10) || char(10) || 'It''s review ' || n
             || ' of {{ watchlist }}.',
           'Report ' || n || '.'
    FROM numbers"#;

/// What each run holds as text, a line to a run, with the command's text read from `column`:
/// that's `prompt` before the update, and `input` after it.
async fn run_texts(db: &DatabaseConnection, column: &str) -> Vec<String> {
    let sql = format!(
        "SELECT runs.id || ' ' || runs.status || ' [' || runs.{column} || '] [' || runs.output
             || ']'
         FROM runs ORDER BY runs.id"
    );
    texts(db, &sql).await
}

/// The columns of `runs`, in the table's order.
async fn run_columns(db: &DatabaseConnection) -> Vec<String> {
    texts(
        db,
        "SELECT info.name FROM pragma_table_info('runs') AS info ORDER BY info.cid",
    )
    .await
}

#[tokio::test]
async fn going_back_drops_the_runs_that_wait_with_a_prompt_of_their_own() {
    let db = empty("back-with-asked-runs").await;
    Migrator::up(&db, None).await.unwrap();
    db.execute_unprepared(
        "INSERT INTO repos (path, url) VALUES ('group/project', '');
         INSERT INTO tasks (name, command, prompt) VALUES ('ad hoc', 'claude -p', 'Review.');
         INSERT INTO task_repos (task_id, repo_id) VALUES (1, 1);",
    )
    .await
    .unwrap();
    let (task, in_repos) = tasks::Model::find(&db, 1).await.unwrap();
    let ask = |prompt: &'static str| {
        let (db, task, in_repos) = (&db, &task, &in_repos);
        async move {
            let asked = runs::Model::queue(db, task, in_repos, prompt).await;
            asked.unwrap().remove(0)
        }
    };
    // One run with a prompt of its own has started, and one is over. Two more wait, and so
    // does a run with no prompt of its own, as a time queues it.
    for (prompt, over) in [("Only !12.", false), ("Only !13.", true)] {
        let started = ask(prompt).await.into_active_model();
        let started = started.started(&db, &task, &in_repos[0], format!("Review. {prompt}"));
        let started = started.await.unwrap();
        if over {
            let over = started.into_active_model();
            let over = over.finished(
                &db,
                runs::Status::Done,
                "Reviewed.".to_string(),
                String::new(),
            );
            over.await.unwrap();
        }
    }
    for prompt in ["Review only.", "Deploy.", ""] {
        ask(prompt).await;
    }
    let all = "SELECT runs.id || ' ' || runs.status || ' [' || runs.prompt || ']'
               FROM runs ORDER BY runs.id";
    assert_eq!(
        texts(&db, all).await,
        [
            "1 running [Only !12.]",
            "2 done [Only !13.]",
            "3 queued [Review only.]",
            "4 queued [Deploy.]",
            "5 queued []",
        ]
    );

    // The release before knows no prompt of a run's own: it would start a run that waits
    // with the task's prompt alone, which is not what was asked. So those two go. A run that
    // has started keeps what its command got, under the old name, and the one with no prompt
    // waits on.
    Migrator::down(&db, Some(3)).await.unwrap();
    assert_eq!(
        texts(&db, all).await,
        [
            "1 running [Review. Only !12.]",
            "2 done [Review. Only !13.]",
            "5 queued []",
        ]
    );
}

#[tokio::test]
async fn what_a_runs_command_got_is_its_input_and_every_run_keeps_it() {
    let db = empty("before-run-prompts").await;
    // The release before: a run's `prompt` is what its command got.
    Migrator::up(&db, Some(11)).await.unwrap();
    db.execute_unprepared(BEFORE_TASKS).await.unwrap();
    db.execute_unprepared(RUNS_ON_THE_BOX).await.unwrap();
    let before = run_texts(&db, "prompt").await;
    assert_eq!(before.len(), 5 + 1150);
    assert_eq!(before[0], "1 done [] []");
    assert_eq!(
        before[5],
        "6 done [You are running in m8r.\n\nIt's review 1 of {{ watchlist }}.] [Report 1.]"
    );
    let columns_before = run_columns(&db).await;
    let at = |columns: &[String], name: &str| columns.iter().position(|column| column == name);
    assert_eq!(at(&columns_before, "input"), None);

    Migrator::up(&db, None).await.unwrap();

    // Every run has its text, under the name that says what it is. None has a prompt of its
    // own: nobody typed one.
    assert_eq!(run_texts(&db, "input").await, before);
    let with_prompt = "SELECT runs.id || '' FROM runs WHERE runs.prompt <> ''";
    assert_eq!(texts(&db, with_prompt).await, [""; 0]);
    // `input` is where `prompt` was, and the run's own prompt is the table's last column.
    let columns = run_columns(&db).await;
    assert_eq!(at(&columns, "input"), at(&columns_before, "prompt"));
    assert_eq!(at(&columns, "prompt"), Some(columns_before.len()));
    // The models read them so.
    let first = runs::Model::find(&db, 6).await.unwrap();
    assert_eq!(
        (
            first.input.as_str(),
            first.prompt.as_str(),
            first.output.as_str()
        ),
        (
            "You are running in m8r.\n\nIt's review 1 of {{ watchlist }}.",
            "",
            "Report 1."
        )
    );
    let last = runs::Model::recent(&db, 1).await.unwrap().remove(0);
    assert_eq!((last.id, last.output.as_str()), (1155, "Report 1150."));
    assert!(last.input.ends_with("It's review 1150 of {{ watchlist }}."));

    // A run that someone asks for now has a prompt of its own, beside its input.
    let (review, in_repos) = tasks::Model::find(&db, 1).await.unwrap();
    let asked = runs::Model::queue(&db, &review, &in_repos[..1], "Only !12.");
    let asked = asked.await.unwrap().remove(0);
    assert_eq!((asked.id, asked.prompt.as_str()), (1156, "Only !12."));
    let started = asked.into_active_model();
    let started = started.started(&db, &review, &in_repos[0], "Review. Only !12.".to_string());
    let started = started.await.unwrap();
    assert_eq!(
        (started.prompt.as_str(), started.input.as_str()),
        ("Only !12.", "Review. Only !12.")
    );

    // Back: a run has one text again, what its command got, under the old name. Each run
    // that was there has what it had, and the new one keeps what its command got.
    Migrator::down(&db, Some(3)).await.unwrap();
    let mut back = run_texts(&db, "prompt").await;
    assert_eq!(back.pop().unwrap(), "1156 running [Review. Only !12.] []");
    assert_eq!(back, before);
    assert_eq!(run_columns(&db).await, columns_before);
    assert_eq!(named(&db, "input").await, [""; 0]);

    // And forward again: the same, and the new run's own prompt is gone with the column
    // that held it.
    Migrator::up(&db, None).await.unwrap();
    let mut again = run_texts(&db, "input").await;
    assert_eq!(again.pop().unwrap(), "1156 running [Review. Only !12.] []");
    assert_eq!(again, before);
    assert_eq!(texts(&db, with_prompt).await, [""; 0]);
    assert_eq!(run_columns(&db).await, columns);
}

/// The OAuth clients and their connections, a line to a row.
async fn as_connections(db: &DatabaseConnection) -> Vec<String> {
    texts(
        db,
        "SELECT 'client ' || oauth_clients.id || ' ' || oauth_clients.client_id
             FROM oauth_clients
           UNION ALL
           SELECT 'connection ' || connections.id || ' of ' || connections.oauth_client_id
               || ' ' || connections.code_digest || ' ' || connections.access_digest
               || ' ' || connections.family_digest
             FROM connections
           ORDER BY 1",
    )
    .await
}

#[tokio::test]
async fn the_update_adds_the_oauth_clients_and_their_connections() {
    let db = empty("before-oauth").await;
    // The release before: a client had the token that the owner made for it, or none.
    Migrator::up(&db, Some(11)).await.unwrap();
    db.execute_unprepared(BEFORE_TASKS).await.unwrap();
    let before = as_schedules(&db).await;
    assert!(ids(&db, "oauth_clients").await.is_err());
    assert!(ids(&db, "connections").await.is_err());

    Migrator::up(&db, None).await.unwrap();
    // Nobody is connected until the owner approves it, and the owner's tokens stay.
    assert_eq!(as_connections(&db).await, [""; 0]);
    assert_eq!(ids(&db, "tokens").await.unwrap(), 5);
    assert_eq!(
        references(&db, "connections").await,
        ["oauth_clients oauth_client_id CASCADE"]
    );

    // A connection is a code first, with no token: many are so at once.
    let code = |client: i64, digest: &str| {
        format!(
            "INSERT INTO connections (oauth_client_id, scope, resource, redirect_uri,
               code_challenge, code_digest, code_expires_at)
             VALUES ({client}, 'repos', 'https://m8r.example.com/mcp',
               'https://app.example.com/callback', 'challenge', '{digest}',
               '2026-12-29T00:00:00+00:00')"
        )
    };
    db.execute_unprepared(
        "INSERT INTO oauth_clients (client_id, client_name, redirect_uris) VALUES
           ('https://app.example.com/client.json', 'Example',
            'https://app.example.com/callback'),
           ('https://other.example.com/client.json', '', '')",
    )
    .await
    .unwrap();
    for (client, digest) in [(1, "code a"), (1, "code b"), (2, "code c")] {
        db.execute_unprepared(&code(client, digest)).await.unwrap();
    }
    // Then it has tokens, and no two connections have the same.
    db.execute_unprepared(
        "UPDATE connections SET access_digest = 'access a', family_digest = 'family a'
         WHERE connections.id = 1",
    )
    .await
    .unwrap();
    for same in [
        "UPDATE connections SET access_digest = 'access a' WHERE connections.id = 2",
        "UPDATE connections SET family_digest = 'family a' WHERE connections.id = 2",
        "UPDATE connections SET code_digest = 'code a' WHERE connections.id = 2",
        "INSERT INTO oauth_clients (client_id)
         VALUES ('https://app.example.com/client.json')",
    ] {
        assert!(db.execute_unprepared(same).await.is_err(), "{same}");
    }
    // No connection is without a client that m8r knows.
    assert!(db.execute_unprepared(&code(3, "code d")).await.is_err());
    assert_eq!(
        as_connections(&db).await,
        [
            "client 1 https://app.example.com/client.json",
            "client 2 https://other.example.com/client.json",
            "connection 1 of 1 code a access a family a",
            "connection 2 of 1 code b  ",
            "connection 3 of 2 code c  ",
        ]
    );

    // A client that goes takes its connections with it, and no other client's.
    db.execute_unprepared("DELETE FROM oauth_clients WHERE oauth_clients.id = 1")
        .await
        .unwrap();
    assert_eq!(
        as_connections(&db).await,
        [
            "client 2 https://other.example.com/client.json",
            "connection 3 of 2 code c  ",
        ]
    );

    // Back: both tables go, and what the release before held is as it was.
    Migrator::down(&db, Some(3)).await.unwrap();
    assert_eq!(named(&db, "oauth").await, [""; 0]);
    assert_eq!(named(&db, "connection").await, [""; 0]);
    assert_eq!(as_schedules(&db).await, before);

    // And forward again: the clients sign in anew.
    Migrator::up(&db, None).await.unwrap();
    assert_eq!(as_connections(&db).await, [""; 0]);
    assert_it_holds_the_tasks(&db).await;
}

/// The sessions and the sign-in codes, a line to a row.
async fn as_sessions(db: &DatabaseConnection) -> Vec<String> {
    texts(
        db,
        "SELECT 'session ' || sessions.id || ' of ' || COALESCE(sessions.passkey_id, 'no')
               || ' passkey ' || sessions.digest || IIF(sessions.by_code, ' by code', '')
             FROM sessions
           UNION ALL
           SELECT 'code ' || sign_in_codes.id || ' of ' || COALESCE(sign_in_codes.session_id, 'no')
               || ' session ' || sign_in_codes.digest || ' '
               || COALESCE(sign_in_codes.used_at, 'not used')
             FROM sign_in_codes
           ORDER BY 1",
    )
    .await
}

/// How the schema makes the table of the used access links, and its index.
async fn used_links(db: &DatabaseConnection) -> Vec<String> {
    let sql = "SELECT COALESCE(sqlite_schema.sql, sqlite_schema.name) FROM sqlite_schema
               WHERE sqlite_schema.tbl_name = 'used_links' ORDER BY 1";
    texts(db, sql).await
}

#[tokio::test]
async fn the_update_adds_the_sessions_and_the_sign_in_codes_and_drops_the_used_links() {
    let db = empty("before-sessions").await;
    // The release before: a session was its cookie alone, and an access link that worked
    // one time was a row once it was used. There's a passkey, and a used link.
    Migrator::up(&db, Some(11)).await.unwrap();
    db.execute_unprepared(BEFORE_TASKS).await.unwrap();
    let before = as_schedules(&db).await;
    let links_before = used_links(&db).await;
    assert_eq!(links_before.len(), 2);
    assert_eq!(ids(&db, "used_links").await.unwrap(), 1);
    assert!(ids(&db, "sessions").await.is_err());
    assert!(ids(&db, "sign_in_codes").await.is_err());

    Migrator::up(&db, None).await.unwrap();
    // Nobody is signed in, and no code works: every browser signs in anew. No link gets in
    // any more, so nothing of the used ones stays. The passkey does.
    assert_eq!(as_sessions(&db).await, [""; 0]);
    assert_eq!(named(&db, "used_link").await, [""; 0]);
    assert_eq!(ids(&db, "passkeys").await.unwrap(), 1);
    let passkey = "SELECT passkeys.id || ' ' || passkeys.name || ' ' || passkeys.credential_id
                       || ' ' || passkeys.credential FROM passkeys";
    assert_eq!(texts(&db, passkey).await, ["1 laptop id {}"]);
    assert_eq!(
        references(&db, "sessions").await,
        ["passkeys passkey_id CASCADE"]
    );
    assert_eq!(
        references(&db, "sign_in_codes").await,
        ["sessions session_id CASCADE"]
    );

    // A session is a passkey's, or a sign-in code's, which has no passkey until it adds
    // one: the row says that a code started it. A passkey has any number of them. A code
    // is of the session that made it, or of none: the command line made it.
    let at = "'2026-12-29T00:00:00+00:00'";
    db.execute_unprepared(&format!(
        "INSERT INTO passkeys (name, credential_id, credential) VALUES ('phone', 'id 2', '{{}}');
         INSERT INTO sessions (digest, passkey_id, last_used_at, expires_at) VALUES
           ('a', 1, {at}, {at}), ('b', 1, {at}, {at}), ('c', NULL, {at}, {at}),
           ('d', 2, {at}, {at});
         UPDATE sessions SET by_code = TRUE WHERE sessions.id IN (3, 4);
         INSERT INTO sign_in_codes (digest, expires_at) VALUES ('e', {at}), ('f', {at});
         INSERT INTO sign_in_codes (digest, session_id, expires_at) VALUES
           ('g', 1, {at}), ('h', 1, {at}), ('i', 4, {at});
         UPDATE sign_in_codes SET used_at = {at} WHERE sign_in_codes.id = 2"
    ))
    .await
    .unwrap();
    // No two sessions have one digest, and no two codes. No session is of a passkey that
    // isn't there, and none is without its two times. No code is of a session that isn't
    // there.
    for wrong in [
        format!("INSERT INTO sessions (digest, last_used_at, expires_at) VALUES ('a', {at}, {at})"),
        format!(
            "INSERT INTO sessions (digest, passkey_id, last_used_at, expires_at)
             VALUES ('g', 3, {at}, {at})"
        ),
        format!("INSERT INTO sessions (digest, last_used_at) VALUES ('g', {at})"),
        format!("INSERT INTO sessions (digest, expires_at) VALUES ('g', {at})"),
        format!("INSERT INTO sessions (last_used_at, expires_at) VALUES ({at}, {at})"),
        format!("INSERT INTO sign_in_codes (digest, expires_at) VALUES ('e', {at})"),
        "INSERT INTO sign_in_codes (digest) VALUES ('j')".to_string(),
        format!("INSERT INTO sign_in_codes (expires_at) VALUES ({at})"),
        format!("INSERT INTO sign_in_codes (digest, session_id, expires_at) VALUES ('j', 5, {at})"),
    ] {
        assert!(db.execute_unprepared(&wrong).await.is_err(), "{wrong}");
    }
    assert_eq!(
        as_sessions(&db).await,
        [
            "code 1 of no session e not used",
            "code 2 of no session f 2026-12-29T00:00:00+00:00",
            "code 3 of 1 session g not used",
            "code 4 of 1 session h not used",
            "code 5 of 4 session i not used",
            "session 1 of 1 passkey a",
            "session 2 of 1 passkey b",
            "session 3 of no passkey c by code",
            "session 4 of 2 passkey d by code",
        ]
    );

    // A passkey that goes takes its sessions with it, and no others. A session that goes
    // takes the codes that it made, and no others.
    db.execute_unprepared("DELETE FROM passkeys WHERE passkeys.id = 1")
        .await
        .unwrap();
    assert_eq!(
        as_sessions(&db).await,
        [
            "code 1 of no session e not used",
            "code 2 of no session f 2026-12-29T00:00:00+00:00",
            "code 5 of 4 session i not used",
            "session 3 of no passkey c by code",
            "session 4 of 2 passkey d by code",
        ]
    );
    db.execute_unprepared("DELETE FROM sessions WHERE sessions.id = 4")
        .await
        .unwrap();
    assert_eq!(
        as_sessions(&db).await,
        [
            "code 1 of no session e not used",
            "code 2 of no session f 2026-12-29T00:00:00+00:00",
            "session 3 of no passkey c by code",
        ]
    );

    // Back: both tables go, with every session and code. The table of the used links is
    // there again as it was made, and empty. The rest is as it was, and the passkey that's
    // left stays.
    Migrator::down(&db, Some(3)).await.unwrap();
    assert_eq!(named(&db, "session").await, [""; 0]);
    assert_eq!(named(&db, "sign_in_code").await, [""; 0]);
    assert_eq!(used_links(&db).await, links_before);
    assert_eq!(ids(&db, "used_links").await.unwrap(), 0);
    assert_eq!(as_schedules(&db).await, before);
    assert_eq!(
        texts(&db, "SELECT passkeys.name FROM passkeys").await,
        ["phone"]
    );

    // And forward again: every browser signs in anew.
    Migrator::up(&db, None).await.unwrap();
    assert_eq!(as_sessions(&db).await, [""; 0]);
    assert_it_holds_the_tasks(&db).await;
}

/// What a database of the release before this one holds of the tools: a row for two of
/// them, the time of their last update, m8r's own task with a run that's over and one that
/// waits, a task of someone's with a run that waits, a task that the file declared, and the
/// errors of two tools, one of them open.
const WITH_TOOLS: &str = "
    INSERT INTO tools (name, version, installed, signed_in)
      VALUES ('claude', '2.1.0', TRUE, TRUE), ('glab', '1.80.0', TRUE, FALSE);
    UPDATE settings SET tools_updated_at = '2026-12-30T10:00:00+00:00',
                        dotfiles_repo = 'git@git.example.com:you/dotfiles.git';
    INSERT INTO repos (path, url) VALUES ('group/project', '');
    INSERT INTO tasks (name, schedule, enabled, command, builtin)
      VALUES ('update tools', 'every day at 04:00', FALSE, '', TRUE),
             ('review', 'every weekday at 06:00', TRUE, 'claude -p', FALSE),
             ('nightly', '', TRUE, 'claude -p', TRUE);
    INSERT INTO task_repos (task_id, repo_id) VALUES (2, 1), (3, 1);
    INSERT INTO runs (name, repo, command, status, task_id, repo_id)
      VALUES ('update tools', '', '', 'done', 1, NULL),
             ('update tools', '', '', 'queued', 1, NULL),
             ('review', 'group/project', 'claude -p', 'queued', 2, 1);
    INSERT INTO errors (subject, message, cleared_at)
      VALUES ('tool glab', 'glab is signed out.', NULL),
             ('tool gh', 'gh is signed out.', '2026-12-30T00:00:00+00:00'),
             ('repo group/project', 'The clone isn''t there.', NULL);
";

/// The runs: each one's id, name, status and task.
async fn as_runs(db: &DatabaseConnection) -> Vec<String> {
    texts(
        db,
        "SELECT runs.id || ' ' || runs.name || ' ' || runs.status || ' of '
                || coalesce(runs.task_id, 'no task')
           FROM runs ORDER BY runs.id",
    )
    .await
}

#[tokio::test]
async fn the_update_drops_the_tools_and_the_task_that_updated_them() {
    let db = empty("before-no-tools").await;
    // The release before: m8r kept a row for each tool, and updated them as a task's run.
    Migrator::up(&db, Some(13)).await.unwrap();
    db.execute_unprepared(WITH_TOOLS).await.unwrap();
    assert_eq!(ids(&db, "tools").await.unwrap(), 2);

    // The dotfiles repo sees to its tools now. The table goes, and the time of the last
    // update with it. The record keeps the rest.
    Migrator::up(&db, None).await.unwrap();
    assert!(ids(&db, "tools").await.is_err());
    assert_eq!(named(&db, "tools").await, [""; 0]);
    let record = record::Model::get(&db).await.unwrap();
    assert_eq!(
        (record.dotfiles_repo.as_str(), record.repos_dir.as_str()),
        ("git@git.example.com:you/dotfiles.git", "~/git")
    );
    // m8r's own task goes, and the other tasks stay as they are: the one that the file
    // declared is builtin still.
    let listed = tasks::Model::list(&db).await.unwrap();
    let kept: Vec<_> = listed
        .iter()
        .map(|(task, repos)| (task.id, task.name.as_str(), task.builtin, repos.len()))
        .collect();
    assert_eq!(kept, [(3, "nightly", true, 1), (2, "review", false, 1)]);
    // Its run that's over stays in the history with no task, and the one that waited
    // goes: nothing would start it. Another task's run waits still.
    assert_eq!(
        as_runs(&db).await,
        ["1 update tools done of no task", "3 review queued of 2"]
    );
    // An open error of a tool ends: nothing would clear it.
    assert_eq!(
        subjects(&db).await,
        [
            "tool glab (cleared)",
            "tool gh (cleared)",
            "repo group/project (open)"
        ]
    );
    let cleared = errors::Entity::find_by_id(1).one(&db).await.unwrap();
    assert!(cleared.unwrap().cleared_at.is_some());

    // Back: the table is there again as it was made, and empty, and no update ever ended.
    Migrator::down(&db, Some(1)).await.unwrap();
    assert_eq!(ids(&db, "tools").await.unwrap(), 0);
    let at = texts(
        &db,
        "SELECT coalesce(settings.tools_updated_at, 'never') FROM settings",
    );
    assert_eq!(at.await, ["never"]);
    db.execute_unprepared("INSERT INTO tools (name) VALUES ('claude')")
        .await
        .unwrap();
    assert!(db
        .execute_unprepared("INSERT INTO tools (name) VALUES ('claude')")
        .await
        .is_err());

    // And forward again.
    Migrator::up(&db, None).await.unwrap();
    assert!(ids(&db, "tools").await.is_err());
    assert_eq!(tasks::Model::list(&db).await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_tasks_when_is_its_schedule_and_no_task_is_builtin() {
    let db = empty("before-schedule").await;
    // The release before: a task's times were its `when`.
    Migrator::up(&db, Some(12)).await.unwrap();
    db.execute_unprepared(
        r#"INSERT INTO tasks (name, category, action, max_items, "when", enabled, command, prompt)
           VALUES ('review', 'pull/merge requests', 'all', 5, 'every weekday at 06:00', TRUE,
                   'claude -p', '{{ watchlist }}'),
                  ('ad hoc', '', 'all', 0, '', FALSE, 'claude -p', '')"#,
    )
    .await
    .unwrap();
    let rows = |column: &'static str| {
        let sql = format!(
            r#"SELECT tasks.id || ' ' || tasks.name || ' [' || tasks."{column}" || '] '
                   || tasks.enabled || ' ' || tasks.max_items || ' ' || tasks.command
               FROM tasks ORDER BY tasks.id"#
        );
        let db = &db;
        async move { texts(db, &sql).await }
    };
    let before = rows("when").await;
    assert_eq!(before.len(), 2);

    // Every task keeps its id and its times, under the new name. None is builtin: the
    // dotfiles repo's file declares those.
    Migrator::up(&db, None).await.unwrap();
    assert_eq!(rows("schedule").await, before);
    let listed = tasks::Model::list(&db).await.unwrap();
    assert!(listed.iter().all(|(task, _)| !task.builtin));
    let (review, _) = tasks::Model::find(&db, 1).await.unwrap();
    assert_eq!(review.schedule, "every weekday at 06:00");
    // A new task says neither, and gets a blank schedule and an ordinary task.
    db.execute_unprepared("INSERT INTO tasks (name, command, prompt) VALUES ('plain', 'cat', '')")
        .await
        .unwrap();
    let (plain, _) = tasks::Model::find(&db, 3).await.unwrap();
    assert_eq!((plain.schedule.as_str(), plain.builtin), ("", false));
    db.execute_unprepared("DELETE FROM tasks WHERE tasks.id = 3")
        .await
        .unwrap();

    // A task that the file declared.
    db.execute_unprepared("UPDATE tasks SET builtin = TRUE WHERE tasks.id = 1")
        .await
        .unwrap();

    // Back: the column has its old name, and the tasks stay.
    Migrator::down(&db, Some(2)).await.unwrap();
    assert_eq!(rows("when").await, before);
    assert_eq!(named(&db, "builtin").await, [""; 0]);

    // And forward again.
    Migrator::up(&db, None).await.unwrap();
    assert_eq!(rows("schedule").await, before);
}
