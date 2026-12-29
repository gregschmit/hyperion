//! The tools that the dotfiles repo's `m8r.toml` declares, and what each one's commands
//! last said. The file says what a tool is, and a row says how the tool is (see
//! `crate::dotfiles`). It isn't `crate::tools`, which is how m8r runs a command.

pub use super::_entities::tools::{ActiveModel, Column, Entity, Model};
use chrono::{DateTime, Utc};
use loco_rs::prelude::*;
use sea_orm::SqlErr;

pub type Tools = Entity;

/// What a tool's `version` and `status` commands said.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Answer {
    /// The first line of what `version` printed. Blank when it failed.
    pub version: String,
    /// Whether `version` succeeded. None: the tool has no such command, or it gave no
    /// answer in time.
    pub installed: Option<bool>,
    /// What `status` printed.
    pub status: String,
    /// Whether `status` succeeded. None: the tool has no such command, it isn't installed,
    /// so m8r didn't ask, or it gave no answer in time.
    pub signed_in: Option<bool>,
}

#[async_trait::async_trait]
impl ActiveModelBehavior for ActiveModel {
    async fn before_save<C>(self, _db: &C, insert: bool) -> std::result::Result<Self, DbErr>
    where
        C: ConnectionTrait,
    {
        if !insert && self.updated_at.is_unchanged() {
            let mut this = self;
            this.updated_at = sea_orm::ActiveValue::Set(chrono::Utc::now().into());
            Ok(this)
        } else {
            Ok(self)
        }
    }
}

impl Model {
    /// The tools, by name.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn list(db: &DatabaseConnection) -> ModelResult<Vec<Self>> {
        Ok(Entity::find().order_by_asc(Column::Name).all(db).await?)
    }

    /// # Errors
    /// When the query fails.
    pub async fn named(db: &DatabaseConnection, name: &str) -> ModelResult<Option<Self>> {
        Ok(Entity::find().filter(Column::Name.eq(name)).one(db).await?)
    }

    /// The file declares the tools with these `names`: each has a row, and no other tool
    /// has one.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn keep(db: &DatabaseConnection, names: &[&str]) -> ModelResult<()> {
        let rows = Self::list(db).await?;
        for name in names {
            if rows.iter().any(|row| row.name == *name) {
                continue;
            }
            let mut row = ActiveModel::new();
            row.name = Set((*name).to_string());
            match row.insert(db).await {
                Ok(_) => {}
                // A page and a tick looked in the same moment: a name has one row.
                Err(err) if matches!(err.sql_err(), Some(SqlErr::UniqueConstraintViolation(_))) => {
                }
                Err(err) => return Err(err.into()),
            }
        }
        let left: Vec<i64> = rows
            .into_iter()
            .filter(|row| !names.contains(&row.name.as_str()))
            .map(|row| row.id)
            .collect();
        if !left.is_empty() {
            Entity::delete_many()
                .filter(Column::Id.is_in(left))
                .exec(db)
                .await?;
        }
        Ok(())
    }

    /// The tool `name` said `answer` to what m8r asked it from `asked_at` on, and that's
    /// when the row was checked. Nothing, if the tool left. Nothing either, if the row has
    /// an answer that was asked for later: an update changed the tool while a slow look
    /// asked it, and then asked it again itself.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn answered(
        db: &DatabaseConnection,
        name: &str,
        answer: &Answer,
        asked_at: DateTime<Utc>,
    ) -> ModelResult<()> {
        let not_newer = Condition::any()
            .add(Column::CheckedAt.is_null())
            .add(Column::CheckedAt.lte(asked_at));
        Entity::update_many()
            .col_expr(Column::Version, Expr::value(answer.version.clone()))
            .col_expr(Column::Installed, Expr::value(answer.installed))
            .col_expr(Column::Status, Expr::value(answer.status.clone()))
            .col_expr(Column::SignedIn, Expr::value(answer.signed_in))
            .col_expr(Column::CheckedAt, Expr::value(asked_at))
            .col_expr(Column::UpdatedAt, Expr::value(Utc::now()))
            .filter(Column::Name.eq(name))
            .filter(not_newer)
            .exec(db)
            .await?;
        Ok(())
    }

    /// m8r ran the `install` or the `update` of the tool `name`, and it failed with `error`.
    /// Blank: it went well.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn ran(db: &DatabaseConnection, name: &str, error: &str) -> ModelResult<()> {
        Entity::update_many()
            .col_expr(Column::Error, Expr::value(error))
            .col_expr(Column::UpdatedAt, Expr::value(Utc::now()))
            .filter(Column::Name.eq(name))
            .exec(db)
            .await?;
        Ok(())
    }

    /// The settings name another dotfiles repo. What a tool's `install` or `update` said
    /// was of the repo before, and it's over. This gives the rows as they are then.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn forget_errors(db: &impl ConnectionTrait) -> ModelResult<Vec<Self>> {
        Entity::update_many()
            .col_expr(Column::Error, Expr::value(""))
            .col_expr(Column::UpdatedAt, Expr::value(Utc::now()))
            .filter(Column::Error.ne(""))
            .exec(db)
            .await?;
        Ok(Entity::find().order_by_asc(Column::Name).all(db).await?)
    }

    /// What's wrong with the tool, for its error. None: all is well, as far as m8r can
    /// tell.
    #[must_use]
    pub fn problem(&self) -> Option<String> {
        let mut problems = Vec::new();
        if !self.error.is_empty() {
            problems.push(self.error.clone());
        }
        if self.installed == Some(false) {
            problems.push("It isn't installed: its version command fails.".to_string());
        }
        if self.signed_in == Some(false) {
            problems.push("It's signed out: its status command fails.".to_string());
        }
        (!problems.is_empty()).then(|| problems.join(" "))
    }
}
