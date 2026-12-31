//! An agent: a tool with a model, an effort and a prompt. A task's runs start it, and so do a
//! session's turns. m8r writes the tool's command line, so that every agent works without
//! asking, prints as it goes, and can take a talk up again.

pub use super::_entities::agents::{ActiveModel, Column, Entity, Model};
use loco_rs::prelude::*;
use serde::{Deserialize, Serialize};

use super::{agent_session_turns as turns, agent_sessions as sessions, agent_tasks, Checked};
use crate::{prompts, tools::quote};

pub type Agents = Entity;

/// A tool that m8r can run as an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Claude,
    Codex,
    Agy,
    Opencode,
}

impl Tool {
    pub const ALL: [Self; 4] = [Self::Claude, Self::Codex, Self::Agy, Self::Opencode];

    /// The tool's name, which is its command.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
            Self::Opencode => "opencode",
        }
    }

    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|tool| tool.as_str() == name.trim())
    }

    /// The tool that a command line starts: its first word.
    #[must_use]
    pub fn of_line(line: &str) -> Option<Self> {
        Self::parse(line.split_whitespace().next()?)
    }

    /// The line for the shell that starts the tool for one prompt, which it gets on stdin.
    /// The tool asks for no permission, and prints a stream of JSON as it works. Blank
    /// `model` or `effort`: the tool's own. With `conversation`, the tool's name for a talk
    /// that it had before, it takes that talk up again.
    #[must_use]
    pub fn line(self, model: &str, effort: &str, conversation: Option<&str>) -> String {
        let (model, effort) = (model.trim(), effort.trim());
        let conversation = conversation.filter(|name| !name.is_empty());
        let mut words: Vec<String> = Vec::new();
        let mut add = |word: &str| words.push(word.to_string());
        // An option with its value, if there's one.
        let option = |name: &str, value: &str| {
            (!value.is_empty()).then(|| format!("{name} {}", word(value)))
        };
        match self {
            Self::Claude => {
                add("claude -p --dangerously-skip-permissions");
                words.extend(option("--model", model));
                words.extend(option("--effort", effort));
                words.push(
                    "--output-format stream-json --verbose --include-partial-messages".to_string(),
                );
                words.extend(conversation.and_then(|name| option("--resume", name)));
            }
            Self::Codex => {
                add("codex exec");
                if conversation.is_some() {
                    add("resume");
                }
                add("--dangerously-bypass-approvals-and-sandbox --skip-git-repo-check --json");
                words.extend(option("-m", model));
                words.extend(option("--effort", effort));
                words.extend(conversation.map(word));
                // The prompt is on stdin.
                words.push("-".to_string());
            }
            Self::Agy => {
                add("agy --dangerously-skip-permissions --output-format stream-json");
                words.extend(option("--model", model));
                words.extend(option("--effort", effort));
                words.extend(conversation.and_then(|name| option("--conversation", name)));
                // It takes its prompt as an argument, so the shell reads stdin for it.
                words.push(r#"-p "$(cat)""#.to_string());
            }
            Self::Opencode => {
                add("opencode run --auto --format json");
                // It has no option for the effort: a model's variant says it.
                let variant = match (model, effort) {
                    ("", _) => String::new(),
                    (model, "") => model.to_string(),
                    (model, effort) => format!("{model}#{effort}"),
                };
                words.extend(option("-m", &variant));
                words.extend(conversation.and_then(|name| option("--session", name)));
            }
        }
        words.join(" ")
    }
}

/// A value as the shell reads it back. A plain word stays as it is, so the line reads as
/// someone would type it.
fn word(value: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "._/:@=+-".contains(c);
    if !value.is_empty() && value.chars().all(plain) {
        return value.to_string();
    }
    quote(value)
}

/// The efforts that an agent's form offers. A tool may know others, and refuse some of these.
pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// What an agent's form and the API send.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Params {
    /// What the agent is called.
    pub name: String,
    /// Its tool: one of `Tool::ALL`, by its name.
    pub tool: String,
    /// The tool's model. Blank: the tool's own choice.
    pub model: String,
    /// How hard the model thinks. Blank: the tool's own choice.
    pub effort: String,
    /// What the agent gets first, before a task's prompt or a session's.
    pub prompt: String,
    /// Whether it's the agent that the home page starts. True moves that here. False changes
    /// nothing: another agent takes it.
    pub default: bool,
}

/// What changes on an agent: only what's there.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Changes {
    pub name: Option<String>,
    pub tool: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub prompt: Option<String>,
    pub default: Option<bool>,
}

impl Params {
    /// A new agent's form: the first of `tools`, the ones that it offers, and m8r's part
    /// for its prompt.
    #[must_use]
    pub fn starter(tools: &[Tool]) -> Self {
        Self {
            tool: tools.first().map_or("", |tool| tool.as_str()).to_string(),
            prompt: format!("{}\n", prompts::M8R_PROMPT),
            ..Self::default()
        }
    }

    /// The agent as it is, with `changes`.
    #[must_use]
    pub fn changed(agent: &Model, changes: Changes) -> Self {
        Self {
            name: changes.name.unwrap_or_else(|| agent.name.clone()),
            tool: changes.tool.unwrap_or_else(|| agent.tool.clone()),
            model: changes.model.unwrap_or_else(|| agent.model.clone()),
            effort: changes.effort.unwrap_or_else(|| agent.effort.clone()),
            prompt: changes.prompt.unwrap_or_else(|| agent.prompt.clone()),
            default: changes.default.unwrap_or(agent.default),
        }
    }

    /// Why these can't be saved, if they can't.
    fn problem(&self) -> Option<String> {
        if self.name.trim().is_empty() {
            return Some("Give the agent a name.".to_string());
        }
        if Tool::parse(&self.tool).is_none() {
            let known: Vec<&str> = Tool::ALL.iter().map(|tool| tool.as_str()).collect();
            return Some(format!("An agent's tool is one of: {}.", known.join(", ")));
        }
        // Each is one word of a command line.
        for (what, value) in [("model", &self.model), ("effort", &self.effort)] {
            let value = value.trim();
            if value.starts_with('-')
                || value.contains(|c: char| c.is_whitespace() || c.is_control())
            {
                return Some(format!(
                    "An agent's {what} is one word, as its tool names it. Blank: the tool's own."
                ));
            }
        }
        prompts::Context::default().compile(&self.prompt).err()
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
    /// Every agent: the default first, then by name.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn list(db: &impl ConnectionTrait) -> ModelResult<Vec<Self>> {
        Ok(Entity::find()
            .order_by_desc(Column::Default)
            .order_by_asc(Column::Name)
            .all(db)
            .await?)
    }

    /// # Errors
    /// `ModelError::EntityNotFound` when there's no such agent.
    pub async fn find(db: &impl ConnectionTrait, id: i64) -> ModelResult<Self> {
        Entity::find_by_id(id)
            .one(db)
            .await?
            .ok_or_else(|| ModelError::EntityNotFound)
    }

    /// The agent that the home page starts, if there's one.
    ///
    /// # Errors
    /// When the query fails.
    pub async fn default(db: &impl ConnectionTrait) -> ModelResult<Option<Self>> {
        Ok(Entity::find()
            .filter(Column::Default.eq(true))
            .one(db)
            .await?)
    }

    /// The agent's tool. None for a name that m8r no longer knows.
    #[must_use]
    pub fn tool(&self) -> Option<Tool> {
        Tool::parse(&self.tool)
    }

    /// The line for the shell that starts the agent (see `Tool::line`). Or why there's
    /// none: m8r no longer knows the agent's tool.
    ///
    /// # Errors
    /// The reason, for whoever asked.
    pub fn line(&self, conversation: Option<&str>) -> Checked<String> {
        let Some(tool) = self.tool() else {
            return Err(format!(
                "m8r doesn't know \"{}\", the tool of the agent \"{}\". Give the agent a \
                 tool that m8r knows.",
                self.tool, self.name
            ));
        };
        Ok(tool.line(&self.model, &self.effort, conversation))
    }

    /// # Errors
    /// When a query fails.
    pub async fn create(db: &DatabaseConnection, params: &Params) -> ModelResult<Checked<Self>> {
        Self::saved(db, None, params).await
    }

    /// Change agent `id`: only what `changes` has.
    ///
    /// # Errors
    /// `ModelError::EntityNotFound` when there's no such agent, or when a query fails.
    pub async fn change(
        db: &DatabaseConnection,
        id: i64,
        changes: Changes,
    ) -> ModelResult<Checked<Self>> {
        let agent = Self::find(db, id).await?;
        let params = Params::changed(&agent, changes);
        Self::saved(db, Some(agent), &params).await
    }

    /// Save `params` as `agent` (none: a new one). The first agent is the default, and an
    /// agent that becomes it takes it from the one that was.
    ///
    /// # Errors
    /// When a query fails.
    pub async fn saved(
        db: &DatabaseConnection,
        agent: Option<Self>,
        params: &Params,
    ) -> ModelResult<Checked<Self>> {
        if let Some(problem) = params.problem() {
            return Ok(Err(problem));
        }
        let name = params.name.trim();
        let named = Entity::find().filter(Column::Name.eq(name)).one(db).await?;
        if named.is_some_and(|other| Some(other.id) != agent.as_ref().map(|agent| agent.id)) {
            return Ok(Err(format!("There's already an agent \"{name}\".")));
        }
        let txn = db.begin().await?;
        let first = Entity::find().count(&txn).await? == 0;
        let was = agent.as_ref().is_some_and(|agent| agent.default);
        let default = params.default || first || was;
        if default && !was {
            Entity::update_many()
                .col_expr(Column::Default, Expr::value(false))
                .filter(Column::Default.eq(true))
                .exec(&txn)
                .await?;
        }
        let new = agent.is_none();
        let mut row = agent.map_or_else(ActiveModel::new, IntoActiveModel::into_active_model);
        row.name = Set(name.to_string());
        row.tool = Set(params.tool.trim().to_string());
        row.model = Set(params.model.trim().to_string());
        row.effort = Set(params.effort.trim().to_string());
        row.prompt = Set(params.prompt.clone());
        row.default = Set(default);
        let saved = if new {
            row.insert(&txn).await?
        } else {
            row.update(&txn).await?
        };
        txn.commit().await?;
        Ok(Ok(saved))
    }

    /// Remove agent `id`, and its sessions with it. An agent that a task uses stays. When
    /// the default goes, the oldest of the others is the default.
    ///
    /// # Errors
    /// `ModelError::EntityNotFound` when there's no such agent, or when a query fails.
    pub async fn remove(db: &DatabaseConnection, id: i64) -> ModelResult<Checked<()>> {
        let agent = Self::find(db, id).await?;
        let txn = db.begin().await?;
        let tasks = agent_tasks::Entity::find()
            .filter(agent_tasks::Column::AgentId.eq(id))
            .order_by_asc(agent_tasks::Column::Name)
            .all(&txn)
            .await?;
        if !tasks.is_empty() {
            let names: Vec<String> = tasks
                .iter()
                .map(|task| format!("\"{}\"", task.name))
                .collect();
            return Ok(Err(format!(
                "\"{}\" is in use: by {}. Give {} another agent first.",
                agent.name,
                names.join(", "),
                if names.len() == 1 {
                    "that task"
                } else {
                    "those tasks"
                },
            )));
        }
        // Its sessions go with it, and none of them goes under an agent that answers.
        let answering = turns::Entity::find()
            .inner_join(sessions::Entity)
            .filter(sessions::Column::AgentId.eq(id))
            .filter(turns::Column::Status.eq(turns::Status::Running.as_str()))
            .count(&txn)
            .await?;
        if answering > 0 {
            return Ok(Err(format!(
                "\"{}\" is answering in a session. Stop it first, or remove the agent when \
                 it's done.",
                agent.name
            )));
        }
        let was_default = agent.default;
        agent.delete(&txn).await?;
        if was_default {
            let next = Entity::find().order_by_asc(Column::Id).one(&txn).await?;
            if let Some(next) = next {
                let mut next = next.into_active_model();
                next.default = Set(true);
                next.update(&txn).await?;
            }
        }
        txn.commit().await?;
        Ok(Ok(()))
    }
}
