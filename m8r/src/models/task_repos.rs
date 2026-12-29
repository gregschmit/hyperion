//! Which repos a task runs in: a row for each.

pub use super::_entities::task_repos::{ActiveModel, Column, Entity, Model};
use sea_orm::entity::prelude::*;

pub type TaskRepos = Entity;

impl ActiveModelBehavior for ActiveModel {}
