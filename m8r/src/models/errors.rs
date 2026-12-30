//! What's wrong now, and what was. Nobody clears an error by hand: whatever raises one
//! clears it too, when its subject is well again.

pub use super::_entities::errors::{ActiveModel, Column, Entity, Model};
use chrono::{Duration, Utc};
use loco_rs::prelude::*;
use sea_orm::SqlErr;

use super::tasks;

pub type Errors = Entity;

/// The errors as a resource (see `tokens::covers`). No scope names it: the errors tell of
/// every part of m8r, so only a scope that covers everything covers them.
pub const RESOURCE: &str = "errors";

/// There's no task. `check_setup` raises it and clears it.
pub const TASKS: &str = "tasks";
/// The scheduler doesn't tick. A page raises it, and a tick clears it.
pub const SCHEDULER: &str = "scheduler";
/// A run can't reach m8r's API. A tick raises and clears it.
pub const API: &str = "API";
/// m8r couldn't see to the account that it manages. A start of the pages raises it, and a
/// start that goes well clears it (see `settings::start`).
pub const ACCOUNT: &str = "account";

/// The dotfiles repo can't be cloned or pulled, or it isn't cloned yet. An update of the
/// tools raises and clears it, and so does a tick (see `crate::dotfiles`).
pub const DOTFILES: &str = "dotfiles";
/// The dotfiles repo's `m8r.toml` can't be read. Whatever reads the file raises and clears
/// it.
pub const FILE: &str = "m8r.toml";
/// m8r can't keep a task as the dotfiles repo's `m8r.toml` declares it. Whatever reads the
/// file raises and clears it (see `tasks::Model::declare`).
pub const FILE_TASKS: &str = "m8r.toml tasks";
/// The file's `install` command failed at an update of the tools, and one that goes well
/// clears it.
pub const INSTALL: &str = "install";
/// An update of the tools, or a tool's command in a terminal, has been in progress for a
/// long time. A look raises and clears it (see `crate::dotfiles::look`).
pub const UPDATE: &str = "update";

/// How long the list keeps an error that was cleared.
const KEPT: Duration = Duration::days(30);

/// The subject of task `id` in `repo`, the path of one of its repos: a run there that
/// fails raises its error, and one that goes well clears it.
#[must_use]
pub fn task(id: i64, repo: &str) -> String {
    format!("{}{repo}", task_start(id))
}

/// How the subjects of task `id` start, whichever repo they're about.
fn task_start(id: i64) -> String {
    format!("task {id} in ")
}

/// The subject of the repo whose clone is at `path`. A tick raises its error and clears it
/// (see `repos::Model::check`).
#[must_use]
pub fn repo(path: &str) -> String {
    format!("repo {path}")
}

/// The subject of passkey `id`, whose row m8r can't read. A sign-in that starts raises its
/// error, and the passkey's removal clears it (see `passkeys::Model::readable`).
#[must_use]
pub fn passkey(id: i64) -> String {
    format!("passkey {id}")
}

/// The subject of the tool `name`, which the dotfiles repo declares. Its error says that
/// it isn't installed, that it's signed out, or that its command failed at an update.
#[must_use]
pub fn tool(name: &str) -> String {
    format!("{TOOL_START}{name}")
}

/// How the subjects of the tools start.
const TOOL_START: &str = "tool ";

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
    /// The errors that aren't cleared, the oldest first. Every page shows them.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn open(db: &DatabaseConnection) -> ModelResult<Vec<Self>> {
        Ok(Entity::find()
            .filter(Column::ClearedAt.is_null())
            .order_by_asc(Column::Id)
            .all(db)
            .await?)
    }

    /// The open errors, and then the latest `limit` that were cleared.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn list(db: &DatabaseConnection, limit: u64) -> ModelResult<Vec<Self>> {
        let mut errors = Self::open(db).await?;
        let cleared = Entity::find()
            .filter(Column::ClearedAt.is_not_null())
            .order_by_desc(Column::ClearedAt)
            .order_by_desc(Column::Id)
            .limit(limit)
            .all(db)
            .await?;
        errors.extend(cleared);
        Ok(errors)
    }

    /// Something is wrong with `subject`. Its one open error says so, with the latest
    /// `message` and the run that failed, until `clear`.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn raise(
        db: &impl ConnectionTrait,
        subject: &str,
        message: &str,
        run_id: Option<i64>,
    ) -> ModelResult<()> {
        let open = Entity::find()
            .filter(Column::Subject.eq(subject))
            .filter(Column::ClearedAt.is_null())
            .one(db)
            .await?;
        if let Some(error) = open {
            if error.message != message || error.run_id != run_id {
                let mut error = error.into_active_model();
                error.message = Set(message.to_string());
                error.run_id = Set(run_id);
                error.update(db).await?;
            }
            return Ok(());
        }
        let mut error = ActiveModel::new();
        error.subject = Set(subject.to_string());
        error.message = Set(message.to_string());
        error.run_id = Set(run_id);
        match error.insert(db).await {
            Ok(_) => Ok(()),
            // Another process raised it in the same moment: a subject has one open error.
            Err(err) if matches!(err.sql_err(), Some(SqlErr::UniqueConstraintViolation(_))) => {
                Ok(())
            }
            Err(err) => Err(err.into()),
        }
    }

    /// `subject` is well: its open error, if it has one, is over. The list keeps it.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn clear(db: &impl ConnectionTrait, subject: &str) -> ModelResult<()> {
        Entity::update_many()
            .col_expr(Column::ClearedAt, Expr::value(Utc::now()))
            .filter(Column::Subject.eq(subject))
            .filter(Column::ClearedAt.is_null())
            .exec(db)
            .await?;
        Ok(())
    }

    /// Task `id` has `repos` now, or with none, it's gone. Its open errors about other
    /// repos are over: no run can clear them any more.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn clear_task<'a>(
        db: &DatabaseConnection,
        id: i64,
        repos: impl IntoIterator<Item = &'a str>,
    ) -> ModelResult<()> {
        let kept: Vec<String> = repos.into_iter().map(|repo| task(id, repo)).collect();
        Entity::update_many()
            .col_expr(Column::ClearedAt, Expr::value(Utc::now()))
            .filter(Column::Subject.starts_with(task_start(id)))
            .filter(Column::Subject.is_not_in(kept))
            .filter(Column::ClearedAt.is_null())
            .exec(db)
            .await?;
        Ok(())
    }

    /// The repo at `path` is gone, or its clone is somewhere else now. The open errors that
    /// name the path are over: the repo's own, and the ones of tasks in it.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn clear_repo(db: &DatabaseConnection, path: &str) -> ModelResult<()> {
        let (own, end) = (repo(path), format!(" in {path}"));
        // Not LIKE: a path can hold its wildcards.
        for error in Self::open(db).await? {
            let subject = &error.subject;
            if *subject == own || (subject.starts_with("task ") && subject.ends_with(&end)) {
                Self::clear(db, subject).await?;
            }
        }
        Ok(())
    }

    /// The dotfiles repo declares the tools with these `names` now, or with none, there's
    /// no dotfiles repo. The open errors of other tools are over.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn clear_tools(db: &DatabaseConnection, names: &[&str]) -> ModelResult<()> {
        let kept: Vec<String> = names.iter().map(|name| tool(name)).collect();
        Entity::update_many()
            .col_expr(Column::ClearedAt, Expr::value(Utc::now()))
            .filter(Column::Subject.starts_with(TOOL_START))
            .filter(Column::Subject.is_not_in(kept))
            .filter(Column::ClearedAt.is_null())
            .exec(db)
            .await?;
        Ok(())
    }

    /// The open error of `subject`.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn open_of(db: &DatabaseConnection, subject: &str) -> ModelResult<Option<Self>> {
        Ok(Entity::find()
            .filter(Column::Subject.eq(subject))
            .filter(Column::ClearedAt.is_null())
            .one(db)
            .await?)
    }

    /// Raise `subject`'s error if there's a `problem`, and clear it if there's none. For a
    /// check that knows both.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn set(
        db: &impl ConnectionTrait,
        subject: &str,
        problem: Option<&str>,
    ) -> ModelResult<()> {
        match problem {
            Some(message) => Self::raise(db, subject, message, None).await,
            None => Self::clear(db, subject).await,
        }
    }

    /// No agent runs without a task of yours, which is an error while it's missing. Every tick
    /// asks, and so does every page, so that the error goes as soon as you look after you put
    /// it right.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn check_setup(db: &DatabaseConnection) -> ModelResult<()> {
        // m8r's own task, which updates the tools, is no work for an agent.
        let own = tasks::Model::own(db).await?.map_or(0, |own| own.id);
        let others = tasks::Entity::find().filter(tasks::Column::Id.ne(own));
        let has_one = others.count(db).await? > 0;
        let problem = "There's no task of yours, so no agent runs. Add one.";
        Self::set(db, TASKS, (!has_one).then_some(problem)).await
    }

    /// Drop the errors that were cleared long ago.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn forget(db: &DatabaseConnection) -> ModelResult<()> {
        Entity::delete_many()
            .filter(Column::ClearedAt.lt(Utc::now() - KEPT))
            .exec(db)
            .await?;
        Ok(())
    }
}
