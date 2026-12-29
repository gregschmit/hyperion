pub mod _entities;
pub mod artifacts;
pub mod connections;
pub mod dashboards;
pub mod errors;
pub mod oauth_clients;
pub mod passkeys;
pub mod repos;
pub mod runs;
pub mod sessions;
pub mod settings;
pub mod sign_in_codes;
pub mod task_repos;
pub mod tasks;
pub mod tokens;
pub mod tools;
pub mod watchlist_items;

/// What a change gives back: the thing as it's saved, or why it can't be saved. That's for
/// whoever asked to fix, so the pages, the API and the MCP tools say it back.
pub type Checked<T> = std::result::Result<T, String>;
