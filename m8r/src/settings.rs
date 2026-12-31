use std::{net::Ipv4Addr, path::PathBuf, time::Duration};

use loco_rs::prelude::*;
use serde::Deserialize;

/// m8r's own settings: the `settings:` block of `config/<env>.yaml`.
#[derive(Debug, Clone, Deserialize)]
pub struct Settings {
    /// Where the app is reached, for the share links, for the sign-in page's address and
    /// for what an OAuth client reads.
    pub url: String,
    /// The shell that starts the tools, as a login shell.
    pub shell: String,
    /// Minutes before a run is killed.
    pub run_limit: u64,
    /// Where the locks go, and what a run prints while it's in progress.
    pub data: PathBuf,
    /// Whether the account that m8r runs as is m8r's own to manage: true in the container,
    /// and nowhere else. Only then does m8r write outside `data` (see
    /// `models::settings::Managed`). Settings that don't say are false.
    #[serde(default)]
    pub managed: bool,
}

impl Settings {
    /// # Errors
    /// When the `settings:` block is missing a key.
    pub fn from_context(ctx: &AppContext) -> Result<Self> {
        ctx.config.settings::<Self>()
    }

    #[must_use]
    pub fn run_limit(&self) -> Duration {
        Duration::from_secs(self.run_limit * 60)
    }

    /// The file that gets what run `run_id` prints, for as long as the run takes.
    #[must_use]
    pub fn output_file(&self, run_id: i64) -> PathBuf {
        self.data.join(format!("run-{run_id}.out"))
    }

    /// The file that gets what turn `turn_id` of a session prints, for as long as the agent
    /// answers.
    #[must_use]
    pub fn turn_file(&self, turn_id: i64) -> PathBuf {
        self.data.join(format!("turn-{turn_id}.out"))
    }

    /// The file that the tick that has a run in progress keeps locked. It has it too while
    /// it sets the account's environment up, clones a repo or updates the environment, so
    /// that no run starts under one of those.
    #[must_use]
    pub fn lock_file(&self) -> PathBuf {
        self.data.join("run.lock")
    }

    /// The file that gets what m8r's last clone and install of the dotfiles repo printed.
    #[must_use]
    pub fn install_file(&self) -> PathBuf {
        self.data.join("install.out")
    }

    /// The file that gets what the dotfiles repo's `update` printed when m8r last ran it.
    #[must_use]
    pub fn update_file(&self) -> PathBuf {
        self.data.join("update.out")
    }

    /// The file that m8r keeps locked while it runs a command of the dotfiles repo by itself
    /// (see `dotfiles::in_progress`).
    #[must_use]
    pub fn step_lock_file(&self) -> PathBuf {
        self.data.join("step.lock")
    }

    /// The file that keeps the last check of the sign-ins (see `dotfiles::Check`).
    #[must_use]
    pub fn auth_check_file(&self) -> PathBuf {
        self.data.join("auth_check.out")
    }

    /// The file that every tick touches, so the pages can tell that the scheduler runs.
    #[must_use]
    pub fn tick_file(&self) -> PathBuf {
        self.data.join("tick")
    }
}

/// The address where a run reaches m8r's pages, on this host: the one that they listen on.
/// Pages that listen on every address (`0.0.0.0`) answer on loopback.
#[must_use]
pub fn local_host(ctx: &AppContext) -> String {
    let binding = &ctx.config.server.binding;
    match binding.parse::<Ipv4Addr>() {
        Ok(address) if address.is_unspecified() => Ipv4Addr::LOCALHOST.to_string(),
        _ => binding.clone(),
    }
}

/// Where a run reaches m8r's API.
#[must_use]
pub fn local_url(ctx: &AppContext) -> String {
    format!("http://{}:{}", local_host(ctx), ctx.config.server.port)
}
