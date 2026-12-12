pub use super::_entities::dashboards::{ActiveModel, Column, Entity, Model};
use loco_rs::prelude::*;
use sea_orm::{sea_query::OnConflict, DatabaseTransaction};

use super::Checked;

pub const LIMIT: u64 = 64;

impl ActiveModelBehavior for ActiveModel {}

/// A dashboard and its artifacts have short names. Agents use those names to refresh them.
pub(super) fn name(value: &str, what: &str) -> Checked<String> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > 120 || value.contains(char::is_control) {
        return Err(format!(
            "Give the {what} a name of 1 to 120 characters on one line."
        ));
    }
    Ok(value.to_string())
}

impl Model {
    /// The first dashboard made is the home page.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn list(db: &DatabaseConnection) -> ModelResult<Vec<Self>> {
        Ok(Entity::find().order_by_asc(Column::Id).all(db).await?)
    }

    /// Open a dashboard by name, creating it if necessary. Two runs can publish to the
    /// same dashboard at the same time.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn open(db: &DatabaseConnection, wanted: &str) -> ModelResult<Checked<Self>> {
        let txn = db.begin().await?;
        let opened = Self::open_in(&txn, wanted).await?;
        if opened.is_ok() {
            txn.commit().await?;
        }
        Ok(opened)
    }

    pub(super) async fn open_in(
        db: &DatabaseTransaction,
        wanted: &str,
    ) -> ModelResult<Checked<Self>> {
        let name = match name(wanted, "dashboard") {
            Ok(name) => name,
            Err(why) => return Ok(Err(why)),
        };
        let mut row = ActiveModel::new();
        row.name = Set(name);
        let dashboard = Entity::insert(row)
            .on_conflict(
                OnConflict::column(Column::Name)
                    .update_column(Column::UpdatedAt)
                    .to_owned(),
            )
            .exec_with_returning(db)
            .await?;
        // Count after taking the write lock. Refreshing an existing name still works at
        // the limit. The caller rolls back a new one that won't fit.
        if Entity::find().count(db).await? > LIMIT {
            return Ok(Err(format!(
                "m8r holds at most {LIMIT} dashboards. Reuse a name or remove one."
            )));
        }
        Ok(Ok(dashboard))
    }

    /// # Errors
    /// When there's no such dashboard or the query fails.
    pub async fn remove(db: &DatabaseConnection, id: i64) -> ModelResult<()> {
        if Entity::delete_by_id(id).exec(db).await?.rows_affected == 0 {
            return Err(ModelError::EntityNotFound);
        }
        Ok(())
    }
}
