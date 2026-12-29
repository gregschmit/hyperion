//! The way from an older database to this one: an update mustn't lose what it says it keeps.

use std::{
    fs,
    time::{Duration, SystemTime},
};

use loco_rs::prelude::*;
use m8r::{
    models::{
        errors, repos, runs, task_repos, tasks, tokens,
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
        ("review", 5, "~/git/rxg")
    );
    // Its times are in the column that says what they are.
    assert_eq!(review.when, "every weekday at 06:00");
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
    assert_eq!(open[0].subject, "task 1 in ~/git/rxg");
    let kept = errors::Model::list(&db, 10).await.unwrap();
    assert_eq!(kept.len(), 2);
    assert_eq!(kept[1].subject, "configuration");
    assert!(kept[1].cleared_at.is_some());

    // And the task runs with what's there.
    let queued = runs::Model::queue(&db, review, in_repos).await.unwrap();
    assert_eq!((queued[0].id, queued[0].status.as_str()), (3, "queued"));

    // Go back to just before the rename of the run status. The runs have the columns of that
    // release there, so the model can't read them.
    Migrator::down(&db, Some(4)).await.unwrap();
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
    // A migration that can't be taken back says so.
    let back = Migrator::down(&db, Some(5)).await;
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

    // The box runs in its checkout, and mustn't write there. A test leaves the file to you.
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
    Migrator::down(&db, Some(3)).await.unwrap();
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
                    task.when.as_str(),
                    task.command.as_str(),
                    task.prompt.as_str(),
                ),
                repos.iter().map(|repo| repo.path.as_str()).collect(),
            )
        })
        .collect();
    let both = vec!["~/git/m8r", "~/git/rxg"];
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
            (errors::task(1, "~/git/rxg"), true, Some(2)),
            (errors::task(2, "~/git/m8r"), false, None),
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
        ("used_links", 1),
    ] {
        assert_eq!(ids(db, table).await.unwrap(), rows, "{table}");
    }

    // Nothing in the schema has the old name, and what points at a task does what it did
    // when the task goes.
    assert_eq!(named(db, "schedul").await, [""; 0]);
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
    Migrator::down(&db, Some(1)).await.unwrap();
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
    tasks::Model::remove(&db, 2).await.unwrap();
    assert_eq!(task_repos::Entity::find().count(&db).await.unwrap(), 2);
    assert!(runs::Model::find(&db, 4).await.is_err());
    assert_eq!(runs::Model::find(&db, 3).await.unwrap().task_id, None);
    // A new task's id goes on from the schedules': a removed one's isn't used again. And a
    // task has no times unless it's given some.
    db.execute_unprepared("INSERT INTO tasks (name) VALUES ('bare')")
        .await
        .unwrap();
    let (bare, in_repos) = tasks::Model::find(&db, 3).await.unwrap();
    assert_eq!((bare.name.as_str(), bare.when.as_str()), ("bare", ""));
    assert!(in_repos.is_empty());
}
