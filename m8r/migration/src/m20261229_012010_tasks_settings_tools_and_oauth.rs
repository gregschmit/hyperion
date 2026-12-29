use loco_rs::schema::rename_column;
use sea_orm_migration::prelude::*;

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
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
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
