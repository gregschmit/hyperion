use loco_rs::schema::{add_column, drop_table, remove_column, table_auto_tz, ColType};
use sea_orm_migration::{prelude::*, schema::*};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    /// The dotfiles repo sees to its tools itself, so m8r keeps no row for a tool, no time
    /// of their last update, and no task that updated them. That task's runs stay in the
    /// history, with no task. A run of it that waits goes: nothing would start it. An open
    /// error of a tool ends here: nothing would clear it.
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        db.execute_unprepared(
            "DELETE FROM runs WHERE runs.status = 'queued' AND runs.task_id IN \
             (SELECT tasks.id FROM tasks WHERE tasks.builtin AND tasks.name = 'update tools')",
        )
        .await?;
        db.execute_unprepared(
            "DELETE FROM tasks WHERE tasks.builtin AND tasks.name = 'update tools'",
        )
        .await?;
        db.execute_unprepared(
            "UPDATE errors SET cleared_at = strftime('%Y-%m-%dT%H:%M:%S+00:00', 'now') \
             WHERE errors.cleared_at IS NULL AND errors.subject LIKE 'tool %'",
        )
        .await?;
        remove_column(m, "settings", "tools_updated_at").await?;
        drop_table(m, "tools").await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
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
}
