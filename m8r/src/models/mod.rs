pub mod _entities;
pub mod agent_session_turns;
pub mod agent_sessions;
pub mod agent_task_repos;
pub mod agent_task_runs;
pub mod agent_tasks;
pub mod agents;
pub mod artifacts;
pub mod connections;
pub mod dashboards;
pub mod errors;
pub mod git_items;
pub mod oauth_clients;
pub mod passkeys;
pub mod repos;
pub mod sessions;
pub mod settings;
pub mod sign_in_codes;
pub mod tokens;

/// What a change gives back: the thing as it's saved, or why it can't be saved. That's for
/// whoever asked to fix, so the pages, the API and the MCP tools say it back.
pub type Checked<T> = std::result::Result<T, String>;
