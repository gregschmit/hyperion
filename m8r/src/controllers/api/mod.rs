//! The JSON API, under `/api`. A session or a token lets a caller in, as it does to the pages,
//! and a token's scope says which resources its holder can use. The access guard checks both
//! (see `initializers::access`), so nothing here does.

use loco_rs::prelude::*;
use serde_json::Value;

use crate::models::Checked;

pub mod agent_sessions;
pub mod agent_task_runs;
pub mod agent_tasks;
pub mod agents;
pub mod git_items;
pub mod repos;
pub mod settings;
pub mod terminals;

/// What a change answers: the thing as it's saved, or a 400 with the reason, which is the
/// caller's to fix.
fn saved<T>(checked: Checked<T>, view: impl FnOnce(&T) -> Value) -> Result<Response> {
    match checked {
        Ok(it) => format::json(view(&it)),
        Err(problem) => bad_request(problem),
    }
}
