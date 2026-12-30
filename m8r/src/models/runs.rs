use std::collections::HashSet;

pub use super::_entities::runs::{ActiveModel, Column, Entity, Model};
use loco_rs::prelude::*;
use sea_orm::{SqliteTransactionMode, TransactionOptions};
use serde::Deserialize;

use super::{
    errors, repos, settings, task_repos,
    tasks::{self, Lines},
    Checked,
};

pub type Runs = Entity;

/// What "Run" sends for a task, from its form or through the API. m8r refuses a field that
/// it doesn't know: with `repo` for `repos`, the task would run in each of its repos.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Params {
    /// The run's own prompt: what to do this time. Blank: the run has none.
    pub prompt: String,
    /// Which of the task's repos to run in: the repos' paths. None: all of them.
    pub repos: Option<Lines>,
}

impl Params {
    /// Whether these choose `repo`, one of the task's. With no choice, that's each of them.
    /// The settings `record` says where a path's clone is.
    #[must_use]
    pub fn chooses(&self, record: &settings::Model, repo: &repos::Model) -> bool {
        let Some(paths) = &self.repos else {
            return true;
        };
        paths.iter().any(|path| repo.is_at(record, path))
    }

    /// The ones of `repos`, a task's, that the runs start in. Or why none can start.
    pub(crate) fn chosen(
        &self,
        record: &settings::Model,
        repos: &[repos::Model],
    ) -> Checked<Vec<repos::Model>> {
        let paths = self.repos.iter().flat_map(Lines::iter);
        for path in paths {
            if !repos.iter().any(|repo| repo.is_at(record, path)) {
                return Err(format!("\"{path}\" isn't one of the task's repos."));
            }
        }
        let chosen: Vec<repos::Model> = repos
            .iter()
            .filter(|repo| self.chooses(record, repo))
            .cloned()
            .collect();
        if chosen.is_empty() {
            return Err("Choose a repo to run in.".to_string());
        }
        Ok(chosen)
    }
}

/// A run's own prompt as m8r keeps it: as typed, without the blank lines before it and the
/// space after it, which say nothing. Its first line keeps its indent.
fn typed(prompt: &str) -> &str {
    let prompt = prompt.trim_end();
    let indent = prompt.len() - prompt.trim_start().len();
    // The first line starts after the last line break that has only space before it.
    let first = prompt[..indent].rfind('\n').map_or(0, |at| at + 1);
    &prompt[first..]
}

/// Where a run is. The table is both the queue and the history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Queued,
    Running,
    Done,
    Failed,
}

impl Status {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }
}

impl Model {
    /// Whether the run has ended, well or not.
    #[must_use]
    pub fn is_over(&self) -> bool {
        [Status::Done.as_str(), Status::Failed.as_str()].contains(&self.status.as_str())
    }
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
    /// The latest runs, newest first.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn recent(db: &DatabaseConnection, limit: u64) -> ModelResult<Vec<Self>> {
        Ok(Entity::find()
            .order_by_desc(Column::Id)
            .limit(limit)
            .all(db)
            .await?)
    }

    /// The runs that `ids` name, newest first. One that's gone is left out.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn among(
        db: &DatabaseConnection,
        ids: impl IntoIterator<Item = i64>,
    ) -> ModelResult<Vec<Self>> {
        Ok(Entity::find()
            .filter(Column::Id.is_in(ids))
            .order_by_desc(Column::Id)
            .all(db)
            .await?)
    }

    /// The runs that aren't over, oldest first: the ones in progress, and the ones that wait.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn unfinished(db: &DatabaseConnection) -> ModelResult<Vec<Self>> {
        Ok(Entity::find()
            .filter(Column::Status.is_in([Status::Queued.as_str(), Status::Running.as_str()]))
            .order_by_asc(Column::Id)
            .all(db)
            .await?)
    }

    /// # Errors
    /// `ModelError::EntityNotFound` when there's no such run.
    pub async fn find(db: &DatabaseConnection, id: i64) -> ModelResult<Self> {
        Entity::find_by_id(id)
            .one(db)
            .await?
            .ok_or_else(|| ModelError::EntityNotFound)
    }

    /// Whether run `id` is in progress.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn is_running(db: &DatabaseConnection, id: i64) -> ModelResult<bool> {
        let run = Entity::find_by_id(id).one(db).await?;
        Ok(run.is_some_and(|run| run.status == Status::Running.as_str()))
    }

    /// The runs that are marked as in progress, oldest first.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn running(db: &DatabaseConnection) -> ModelResult<Vec<Self>> {
        Ok(Entity::find()
            .filter(Column::Status.eq(Status::Running.as_str()))
            .order_by_asc(Column::Id)
            .all(db)
            .await?)
    }

    /// Queue a run of `task` in each of `repos`, and give them back. Each has `prompt` for
    /// its own: blank when a time starts it, or when nobody typed one. Where a run with that
    /// same prompt already waits, that's the one: whoever asks twice gets one run. Another
    /// prompt is another run, which starts after it.
    ///
    /// One of `repos` that the task no longer runs in gets no run: someone can change the
    /// task after the caller read its repos.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn queue(
        db: &DatabaseConnection,
        task: &tasks::Model,
        repos: &[repos::Model],
        prompt: &str,
    ) -> ModelResult<Vec<Self>> {
        let prompt = typed(prompt);
        // Two who ask at the same moment must not both find that nothing waits. So this
        // takes SQLite's write lock before it looks, and the second waits for the first.
        let options = TransactionOptions {
            sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
            ..TransactionOptions::default()
        };
        let txn = db.begin_with_options(options).await?;
        // Under that lock, the task's repos are what they are: no change can come between.
        let own = task_repos::Entity::find()
            .filter(task_repos::Column::TaskId.eq(task.id))
            .all(&txn)
            .await?;
        let mut runs = Vec::new();
        for repo in repos {
            if !own.iter().any(|row| row.repo_id == repo.id) {
                continue;
            }
            let waiting = Entity::find()
                .filter(Column::Status.eq(Status::Queued.as_str()))
                .filter(Column::TaskId.eq(task.id))
                .filter(Column::RepoId.eq(repo.id))
                .filter(Column::Prompt.eq(prompt))
                .order_by_asc(Column::Id)
                .one(&txn)
                .await?;
            if let Some(run) = waiting {
                runs.push(run);
                continue;
            }
            let mut run = ActiveModel::new();
            run.task_id = Set(Some(task.id));
            run.copy(task, repo);
            run.status = Set(Status::Queued.as_str().to_string());
            run.prompt = Set(prompt.to_string());
            runs.push(run.insert(&txn).await?);
        }
        txn.commit().await?;
        Ok(runs)
    }

    /// Queue the run of m8r's own `task`, which updates the tools (see
    /// `tasks::UPDATE_TOOLS`): one run, in no repo and with no prompt. Where one waits
    /// already, that's the one.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn queue_own(db: &DatabaseConnection, task: &tasks::Model) -> ModelResult<Self> {
        // As `queue`: two who ask at the same moment get one run.
        let options = TransactionOptions {
            sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate),
            ..TransactionOptions::default()
        };
        let txn = db.begin_with_options(options).await?;
        if let Some(run) = Self::waiting_of(&txn, task.id).await? {
            return Ok(run);
        }
        let mut run = ActiveModel::new();
        run.task_id = Set(Some(task.id));
        run.name = Set(task.name.clone());
        run.repo = Set(String::new());
        run.status = Set(Status::Queued.as_str().to_string());
        let run = run.insert(&txn).await?;
        txn.commit().await?;
        Ok(run)
    }

    /// The run of task `task_id` that has waited the longest, if one waits.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn waiting_of(db: &impl ConnectionTrait, task_id: i64) -> ModelResult<Option<Self>> {
        Ok(Entity::find()
            .filter(Column::Status.eq(Status::Queued.as_str()))
            .filter(Column::TaskId.eq(task_id))
            .order_by_asc(Column::Id)
            .one(db)
            .await?)
    }

    /// Take back run `id`, which waits: it goes, and never starts. False for a run that has
    /// started: that one stays.
    ///
    /// # Errors
    /// `ModelError::EntityNotFound` when there's no such run, or when a query fails.
    pub async fn remove(db: &DatabaseConnection, id: i64) -> ModelResult<bool> {
        // One statement asks and removes: a tick may start the run at this moment.
        let removed = Entity::delete_many()
            .filter(Column::Id.eq(id))
            .filter(Column::Status.eq(Status::Queued.as_str()))
            .exec(db)
            .await?;
        if removed.rows_affected > 0 {
            return Ok(true);
        }
        Self::find(db, id).await?;
        Ok(false)
    }

    /// Drop the queued runs of task `task_id` in repos that aren't among `kept`: the task
    /// doesn't run there any more. With none kept, it has no queued run left.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn unqueue(
        db: &impl ConnectionTrait,
        task_id: i64,
        kept: &[repos::Model],
    ) -> ModelResult<()> {
        let kept = kept.iter().map(|repo| repo.id);
        Entity::delete_many()
            .filter(Column::Status.eq(Status::Queued.as_str()))
            .filter(Column::TaskId.eq(task_id))
            .filter(
                Condition::any()
                    .add(Column::RepoId.is_null())
                    .add(Column::RepoId.is_not_in(kept)),
            )
            .exec(db)
            .await?;
        Ok(())
    }

    /// The run that has waited the longest. The run of m8r's own task isn't one of these:
    /// it starts no command in a repo, and the tick takes it by itself (see `waiting_of`).
    ///
    /// # Errors
    /// When the query fails.
    pub async fn next(db: &DatabaseConnection) -> ModelResult<Option<Self>> {
        let own = tasks::Entity::find()
            .filter(tasks::Column::Builtin.eq(true))
            .filter(tasks::Column::Name.eq(tasks::UPDATE_TOOLS))
            .one(db)
            .await?;
        let mut queued = Entity::find().filter(Column::Status.eq(Status::Queued.as_str()));
        if let Some(own) = own {
            let others = Condition::any()
                .add(Column::TaskId.is_null())
                .add(Column::TaskId.ne(own.id));
            queued = queued.filter(others);
        }
        Ok(queued.order_by_asc(Column::Id).one(db).await?)
    }

    /// The runs that start next, together: the one that has waited the longest, and the other
    /// queued runs of its task, one for each of its repos. Where several wait in one repo,
    /// each with a prompt of its own, that's the oldest of them: the others start after it.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn next_batch(db: &DatabaseConnection) -> ModelResult<Vec<Self>> {
        let Some(first) = Self::next(db).await? else {
            return Ok(Vec::new());
        };
        // It has no task, so it has no others.
        let Some(task_id) = first.task_id else {
            return Ok(vec![first]);
        };
        let queued = Entity::find()
            .filter(Column::Status.eq(Status::Queued.as_str()))
            .filter(Column::TaskId.eq(task_id))
            .order_by_asc(Column::Id)
            .all(db)
            .await?;
        // Two runs mustn't work in one clone at once. A run whose repo is gone works in none.
        let mut repos = HashSet::new();
        Ok(queued
            .into_iter()
            .filter(|run| run.repo_id.is_none_or(|repo| repos.insert(repo)))
            .collect())
    }

    /// Fail the runs that are marked as running. Only the tick that holds the run lock calls
    /// this, before it starts a run, so whatever ran these is gone.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn fail_running(db: &DatabaseConnection, why: &str) -> ModelResult<()> {
        let running = Entity::find()
            .filter(Column::Status.eq(Status::Running.as_str()))
            .all(db)
            .await?;
        for run in running {
            let output = run.output.clone();
            run.into_active_model()
                .finished(db, Status::Failed, output, why.to_string())
                .await?;
        }
        Ok(())
    }
}

impl ActiveModel {
    /// What the history keeps of the run's task and of its repo, which can change or go:
    /// the task's name and command, and the repo's path.
    fn copy(&mut self, task: &tasks::Model, repo: &repos::Model) {
        self.name = Set(task.name.clone());
        self.command = Set(task.command.clone());
        self.repo_id = Set(Some(repo.id));
        self.repo = Set(repo.path.clone());
    }

    /// The run of m8r's own task starts: it has no repo, no command and no input.
    ///
    /// # Errors
    /// When the update fails: `DbErr::RecordNotUpdated` when the run is gone.
    pub async fn started_own(mut self, db: &DatabaseConnection) -> ModelResult<Model> {
        self.status = Set(Status::Running.as_str().to_string());
        self.started_at = Set(Some(chrono::Utc::now().into()));
        Ok(self.update(db).await?)
    }

    /// The run starts, with this input: what its command gets on stdin. It takes its task and
    /// its repo as they are now.
    ///
    /// # Errors
    /// When the update fails: `DbErr::RecordNotUpdated` when the run is gone.
    pub async fn started(
        mut self,
        db: &DatabaseConnection,
        task: &tasks::Model,
        repo: &repos::Model,
        input: String,
    ) -> ModelResult<Model> {
        self.copy(task, repo);
        self.status = Set(Status::Running.as_str().to_string());
        self.input = Set(input);
        self.started_at = Set(Some(chrono::Utc::now().into()));
        Ok(self.update(db).await?)
    }

    /// The run is over: `output` is what its command printed, and `error` is why m8r calls it
    /// failed, if it does. A run that failed raises the error of its task in its repo, and
    /// one that went well clears it.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn finished(
        mut self,
        db: &DatabaseConnection,
        status: Status,
        output: String,
        error: String,
    ) -> ModelResult<Model> {
        self.status = Set(status.as_str().to_string());
        self.output = Set(output);
        self.error = Set(error);
        self.finished_at = Set(Some(chrono::Utc::now().into()));
        let run = self.update(db).await?;
        // An error needs a later run that can clear it. A run whose task or repo is gone
        // has none, and neither has one whose task left its repo while it ran.
        let (Some(task_id), Some(repo_id)) = (run.task_id, run.repo_id) else {
            return Ok(run);
        };
        let still = task_repos::Entity::find_by_id((task_id, repo_id))
            .one(db)
            .await?;
        if still.is_none() {
            return Ok(run);
        }
        let repo = repos::Model::find(db, repo_id).await?;
        let subject = errors::task(task_id, &repo.path);
        if status == Status::Failed {
            let message = format!("Run {} ({}) failed: {}", run.id, run.name, run.error);
            errors::Model::raise(db, &subject, &message, Some(run.id)).await?;
        } else {
            errors::Model::clear(db, &subject).await?;
        }
        Ok(run)
    }
}
