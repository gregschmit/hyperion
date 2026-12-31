//! A turn of a session: one prompt to the session's agent, and the agent's answer. The
//! pages' process starts it at once, and keeps it until it's over (see `crate::turns`).

pub use super::_entities::agent_session_turns::{ActiveModel, Column, Entity, Model};
use loco_rs::prelude::*;

pub type AgentSessionTurns = Entity;

/// What m8r says of a turn that it finds in progress when it starts: whatever answered is
/// gone.
pub const M8R_STOPPED: &str = "m8r stopped while the agent was answering.";

/// Where a turn is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// The agent is answering.
    Running,
    Done,
    Failed,
    /// Someone stopped the agent.
    Stopped,
}

impl Status {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
        }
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
    /// Whether the turn has ended, however it did.
    #[must_use]
    pub fn is_over(&self) -> bool {
        self.status != Status::Running.as_str()
    }

    /// # Errors
    /// `ModelError::EntityNotFound` when there's no such turn.
    pub async fn find(db: &impl ConnectionTrait, id: i64) -> ModelResult<Self> {
        Entity::find_by_id(id)
            .one(db)
            .await?
            .ok_or_else(|| ModelError::EntityNotFound)
    }

    /// Whether turn `id` is in progress.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn is_running(db: &impl ConnectionTrait, id: i64) -> ModelResult<bool> {
        let turn = Entity::find_by_id(id).one(db).await?;
        Ok(turn.is_some_and(|turn| !turn.is_over()))
    }

    /// The turns of session `session_id`, the oldest first.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn of_session(db: &impl ConnectionTrait, session_id: i64) -> ModelResult<Vec<Self>> {
        Ok(Entity::find()
            .filter(Column::AgentSessionId.eq(session_id))
            .order_by_asc(Column::Id)
            .all(db)
            .await?)
    }

    /// The turns that are marked as in progress, the oldest first.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn running(db: &impl ConnectionTrait) -> ModelResult<Vec<Self>> {
        Ok(Entity::find()
            .filter(Column::Status.eq(Status::Running.as_str()))
            .order_by_asc(Column::Id)
            .all(db)
            .await?)
    }

    /// Fail the turns that are marked as in progress. The pages' process calls this when it
    /// starts: it keeps the turns, so whatever answered these is gone.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn fail_running(db: &DatabaseConnection) -> ModelResult<()> {
        for turn in Self::running(db).await? {
            let output = turn.output.clone();
            turn.into_active_model()
                .finished(db, Status::Failed, output, M8R_STOPPED.to_string())
                .await?;
        }
        Ok(())
    }
}

impl ActiveModel {
    /// The turn is over: `output` is what the agent said and did, and `error` is why m8r
    /// calls the turn failed, if it does.
    ///
    /// # Errors
    /// When the update fails: `DbErr::RecordNotUpdated` when the turn is gone.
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
        Ok(self.update(db).await?)
    }
}
