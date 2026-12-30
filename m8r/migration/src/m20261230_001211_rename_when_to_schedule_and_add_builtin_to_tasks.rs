use loco_rs::schema::{add_column, remove_column, rename_column, ColType};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    /// A task's times are its `schedule`. A `builtin` task is one that m8r keeps by its
    /// name: its own, which updates the tools, and each one that the dotfiles repo's
    /// `m8r.toml` declares. m8r makes its own task itself, so this adds no row.
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        rename_column(m, "tasks", "when", "schedule").await?;
        add_column(m, "tasks", "builtin", ColType::BooleanWithDefault(false)).await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // m8r's own task has no command and no repo, and a task before this had both. Its
        // runs stay in the history, with no task.
        m.get_connection()
            .execute_unprepared(
                "DELETE FROM tasks WHERE tasks.builtin AND tasks.name = 'update tools'",
            )
            .await?;
        remove_column(m, "tasks", "builtin").await?;
        rename_column(m, "tasks", "schedule", "when").await
    }
}
