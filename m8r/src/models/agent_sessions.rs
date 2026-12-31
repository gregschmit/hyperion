//! A session: a talk with an agent. Someone types a prompt, the agent answers, and they can
//! reply. Each prompt with its answer is a turn (see `agent_session_turns`).
//!
//! A session keeps the tool that it began with, and the tool's own name for the talk, so
//! that a reply takes the talk up again. It works in one place from its start to its end:
//! the clone of its repo, or the account's home.

use std::collections::HashMap;

pub use super::_entities::agent_sessions::{ActiveModel, Column, Entity, Model};
use loco_rs::prelude::*;
use serde::Deserialize;

use super::{
    agent_session_turns::{self as turns, Status},
    agents::{self, Tool},
    repos, Checked,
};
use crate::prompts;

pub type AgentSessions = Entity;

/// How many characters of its first prompt a session has for a name.
const NAME_LENGTH: usize = 80;

/// What starts a session, from a form or through the API.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Params {
    /// The agent to talk with. None: the default one.
    pub agent_id: Option<i64>,
    /// The repo whose clone the agent works in. None: the account's home.
    pub repo_id: Option<i64>,
    /// What the agent gets, after its own prompt.
    pub prompt: String,
}

/// What a reply sends.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Reply {
    pub prompt: String,
}

/// A session in a list: its last turn says where it is.
pub type Listed = (Model, Option<turns::Model>);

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

/// A prompt's first line that says something, as a session's name.
fn name_of(prompt: &str) -> String {
    let line = prompt.lines().map(str::trim).find(|line| !line.is_empty());
    line.unwrap_or_default().chars().take(NAME_LENGTH).collect()
}

/// Why `prompt` starts no turn, if it doesn't.
fn problem(prompt: &str) -> Option<String> {
    prompt
        .trim()
        .is_empty()
        .then(|| "Say what the agent is to do.".to_string())
}

impl Model {
    /// # Errors
    /// `ModelError::EntityNotFound` when there's no such session.
    pub async fn find(db: &impl ConnectionTrait, id: i64) -> ModelResult<Self> {
        Entity::find_by_id(id)
            .one(db)
            .await?
            .ok_or_else(|| ModelError::EntityNotFound)
    }

    /// The latest sessions of every agent, newest first, each with its last turn.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn recent(db: &impl ConnectionTrait, limit: u64) -> ModelResult<Vec<Listed>> {
        let sessions = Entity::find()
            .order_by_desc(Column::Id)
            .limit(limit)
            .all(db)
            .await?;
        Self::listed(db, sessions).await
    }

    /// The latest sessions of agent `agent_id`, newest first, each with its last turn.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn of_agent(
        db: &impl ConnectionTrait,
        agent_id: i64,
        limit: u64,
    ) -> ModelResult<Vec<Listed>> {
        let sessions = Entity::find()
            .filter(Column::AgentId.eq(agent_id))
            .order_by_desc(Column::Id)
            .limit(limit)
            .all(db)
            .await?;
        Self::listed(db, sessions).await
    }

    /// Each of `sessions` with its last turn.
    async fn listed(db: &impl ConnectionTrait, sessions: Vec<Self>) -> ModelResult<Vec<Listed>> {
        // A turn is long, and a list needs little of it. So only each session's last one.
        let mut last: HashMap<i64, turns::Model> = HashMap::new();
        for session in &sessions {
            let turn = turns::Entity::find()
                .filter(turns::Column::AgentSessionId.eq(session.id))
                .order_by_desc(turns::Column::Id)
                .one(db)
                .await?;
            last.extend(turn.map(|turn| (session.id, turn)));
        }
        Ok(sessions
            .into_iter()
            .map(|session| {
                let turn = last.remove(&session.id);
                (session, turn)
            })
            .collect())
    }

    /// The session's tool. None for a name that m8r no longer knows.
    #[must_use]
    pub fn tool(&self) -> Option<Tool> {
        Tool::parse(&self.tool)
    }

    /// Start a session with `agent`, in the clone of `repo` or with none in the directory of
    /// the clones: the session, and its first turn, which is in progress from now. Whoever
    /// calls this starts the agent (see `crate::turns`).
    ///
    /// # Errors
    /// When a query fails.
    pub async fn start(
        db: &DatabaseConnection,
        agent: &agents::Model,
        repo: Option<&repos::Model>,
        prompt: &str,
    ) -> ModelResult<Checked<(Self, turns::Model)>> {
        if let Some(problem) = problem(prompt) {
            return Ok(Err(problem));
        }
        let line = match agent.line(None) {
            Ok(line) => line,
            Err(why) => return Ok(Err(why)),
        };
        let input = match prompts::compile_session(repo, &agent.prompt, prompt) {
            Ok(input) => input,
            Err(why) => return Ok(Err(format!("The agent's prompt: {why}"))),
        };
        let txn = db.begin().await?;
        let mut session = ActiveModel::new();
        session.agent_id = Set(agent.id);
        session.repo_id = Set(repo.map(|repo| repo.id));
        session.name = Set(name_of(prompt));
        session.tool = Set(agent.tool.clone());
        let session = session.insert(&txn).await?;
        let turn = turn(&txn, session.id, line, prompt, input).await?;
        txn.commit().await?;
        Ok(Ok((session, turn)))
    }

    /// Reply in the session: its next turn, which is in progress from now. One turn at a
    /// time, and with the tool that the session began with: the talk is that tool's.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn reply(
        &self,
        db: &DatabaseConnection,
        prompt: &str,
    ) -> ModelResult<Checked<turns::Model>> {
        if let Some(problem) = problem(prompt) {
            return Ok(Err(problem));
        }
        let agent = agents::Model::find(db, self.agent_id).await?;
        if agent.tool != self.tool {
            return Ok(Err(format!(
                "This session began with {}, and its agent is {} now. Start a new session.",
                self.tool, agent.tool
            )));
        }
        let line = match agent.line(Some(&self.conversation)) {
            Ok(line) => line,
            Err(why) => return Ok(Err(why)),
        };
        // The talk has the agent's prompt already, if the tool kept it. A tool that never
        // said the talk's name starts anew, so it gets the agent's prompt again.
        let input = if self.conversation.is_empty() {
            let repo = match self.repo_id {
                Some(id) => repos::Entity::find_by_id(id).one(db).await?,
                None => None,
            };
            match prompts::compile_session(repo.as_ref(), &agent.prompt, prompt) {
                Ok(input) => input,
                Err(why) => return Ok(Err(format!("The agent's prompt: {why}"))),
            }
        } else {
            prompt.to_string()
        };
        let txn = db.begin().await?;
        let answering = turns::Entity::find()
            .filter(turns::Column::AgentSessionId.eq(self.id))
            .filter(turns::Column::Status.eq(Status::Running.as_str()))
            .count(&txn)
            .await?;
        if answering > 0 {
            return Ok(Err(
                "The agent is still answering. Reply when it's done, or stop it.".to_string(),
            ));
        }
        let turn = turn(&txn, self.id, line, prompt, input).await?;
        // The session is as new as its last turn.
        let mut session = self.clone().into_active_model();
        session.updated_at = Set(chrono::Utc::now().into());
        session.update(&txn).await?;
        txn.commit().await?;
        Ok(Ok(turn))
    }

    /// The tool said its name for the talk: the session's next turn takes the talk up by it.
    ///
    /// # Errors
    /// When the update fails.
    pub async fn talk_is(db: &DatabaseConnection, id: i64, conversation: &str) -> ModelResult<()> {
        Entity::update_many()
            .col_expr(Column::Conversation, Expr::value(conversation))
            .filter(Column::Id.eq(id))
            .exec(db)
            .await?;
        Ok(())
    }

    /// Remove session `id`, and its turns with it. A session whose agent is answering stays
    /// until the turn is over.
    ///
    /// # Errors
    /// `ModelError::EntityNotFound` when there's no such session, or when a query fails.
    pub async fn remove(db: &DatabaseConnection, id: i64) -> ModelResult<Checked<()>> {
        let session = Self::find(db, id).await?;
        let txn = db.begin().await?;
        let answering = turns::Entity::find()
            .filter(turns::Column::AgentSessionId.eq(id))
            .filter(turns::Column::Status.eq(Status::Running.as_str()))
            .count(&txn)
            .await?;
        if answering > 0 {
            return Ok(Err(
                "The agent is answering. Stop it first, or remove the session when it's done."
                    .to_string(),
            ));
        }
        session.delete(&txn).await?;
        txn.commit().await?;
        Ok(Ok(()))
    }
}

/// A new turn of session `session_id`, in progress.
async fn turn(
    db: &impl ConnectionTrait,
    session_id: i64,
    line: String,
    prompt: &str,
    input: String,
) -> ModelResult<turns::Model> {
    let mut turn = turns::ActiveModel::new();
    turn.agent_session_id = Set(session_id);
    turn.status = Set(Status::Running.as_str().to_string());
    turn.command = Set(line);
    turn.prompt = Set(prompt.to_string());
    turn.input = Set(input);
    Ok(turn.insert(db).await?)
}
