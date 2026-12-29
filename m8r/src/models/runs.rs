pub use super::_entities::runs::{ActiveModel, Column, Entity, Model};
use loco_rs::prelude::*;

use super::{errors, repos, task_repos, tasks};

pub type Runs = Entity;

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

    /// Queue a run of `task` in each of `repos`, which are its own, and give them back.
    /// Where one already waits, that's the one.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn queue(
        db: &DatabaseConnection,
        task: &tasks::Model,
        repos: &[repos::Model],
    ) -> ModelResult<Vec<Self>> {
        let txn = db.begin().await?;
        let mut runs = Vec::new();
        for repo in repos {
            let waiting = Entity::find()
                .filter(Column::Status.eq(Status::Queued.as_str()))
                .filter(Column::TaskId.eq(task.id))
                .filter(Column::RepoId.eq(repo.id))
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
            runs.push(run.insert(&txn).await?);
        }
        txn.commit().await?;
        Ok(runs)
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

    /// The run that has waited the longest.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn next(db: &DatabaseConnection) -> ModelResult<Option<Self>> {
        Ok(Entity::find()
            .filter(Column::Status.eq(Status::Queued.as_str()))
            .order_by_asc(Column::Id)
            .one(db)
            .await?)
    }

    /// The runs that start next, together: the one that has waited the longest, and the other
    /// queued runs of its task, which has one for each of its repos.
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
        Ok(Entity::find()
            .filter(Column::Status.eq(Status::Queued.as_str()))
            .filter(Column::TaskId.eq(task_id))
            .order_by_asc(Column::Id)
            .all(db)
            .await?)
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

    /// The run starts, with this prompt. It takes its task and its repo as they are now.
    ///
    /// # Errors
    /// When the update fails.
    pub async fn started(
        mut self,
        db: &DatabaseConnection,
        task: &tasks::Model,
        repo: &repos::Model,
        prompt: String,
    ) -> ModelResult<Model> {
        self.copy(task, repo);
        self.status = Set(Status::Running.as_str().to_string());
        self.prompt = Set(prompt);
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
