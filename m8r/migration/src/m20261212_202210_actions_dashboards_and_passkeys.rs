use loco_rs::schema::{drop_table, table_auto_tz};
use sea_orm_migration::{prelude::*, schema::*};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // A request on an issue is enough to ask for triage. Leave implementation to an
        // explicit "work" action.
        m.get_connection()
            .execute_unprepared(
                "ALTER TABLE watchlist_items ADD COLUMN action varchar NOT NULL DEFAULT '';
                 UPDATE watchlist_items SET action = CASE watchlist_items.category
                   WHEN 'issues' THEN 'triage' ELSE 'review' END
                   WHERE watchlist_items.requested;
                 ALTER TABLE watchlist_items DROP COLUMN requested;",
            )
            .await?;

        m.create_table(
            table_auto_tz(Alias::new("dashboards"))
                .col(big_pk_auto(Alias::new("id")))
                .col(string_uniq(Alias::new("name")).default(""))
                .to_owned(),
        )
        .await?;

        let mut artifacts = table_auto_tz(Alias::new("artifacts"));
        artifacts
            .col(big_pk_auto(Alias::new("id")))
            .col(string(Alias::new("name")).default(""))
            .col(string(Alias::new("url")).default(""))
            .col(text(Alias::new("html")).default(""))
            .check(Expr::cust("(url = '') <> (html = '')"))
            .check(Expr::cust("(dashboard_id IS NULL) <> (run_id IS NULL)"));
        // Publishing again under the same name replaces that artifact. SQLite allows
        // multiple NULLs in a unique index, so only the index for its owner applies.
        for (column, parent) in [("dashboard_id", "dashboards"), ("run_id", "runs")] {
            artifacts
                .col(big_integer_null(Alias::new(column)))
                .foreign_key(
                    ForeignKey::create()
                        .from(Alias::new("artifacts"), Alias::new(column))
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
            table_auto_tz(Alias::new("passkeys"))
                .col(big_pk_auto(Alias::new("id")))
                .col(string(Alias::new("name")).default(""))
                .col(string_uniq(Alias::new("credential_id")))
                .col(text(Alias::new("credential")))
                .col(timestamp_with_time_zone_null(Alias::new("last_used_at")))
                .to_owned(),
        )
        .await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        drop_table(m, "passkeys").await?;
        drop_table(m, "artifacts").await?;
        drop_table(m, "dashboards").await?;
        m.get_connection()
            .execute_unprepared(
                "ALTER TABLE watchlist_items ADD COLUMN requested boolean NOT NULL DEFAULT FALSE;
                 UPDATE watchlist_items SET requested = (watchlist_items.action <> '');
                 ALTER TABLE watchlist_items DROP COLUMN action;",
            )
            .await?;
        Ok(())
    }
}
