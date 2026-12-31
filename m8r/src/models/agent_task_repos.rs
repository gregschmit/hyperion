//! Which repos a task runs in: a row for each.

pub use super::_entities::agent_task_repos::{ActiveModel, Column, Entity, Model};
use sea_orm::entity::prelude::*;

pub type AgentTaskRepos = Entity;

impl ActiveModelBehavior for ActiveModel {}
