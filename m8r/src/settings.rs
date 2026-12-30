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
    /// The agent's command, which a new task starts with. A run pipes its input to its
    /// task's own command.
    pub agent: String,
    /// Minutes before a run is killed.
    pub run_limit: u64,
    /// Where the locks go, and what a run prints while it's in progress.
    pub data: PathBuf,
    /// Whether the account that m8r runs as is m8r's own to manage: true in the container,
    /// and nowhere else. Only then does m8r write outside `data` (see
    /// `models::settings::Managed`). Settings that don't say are false.
    #[serde(default)]
    pub managed: bool,
    /// m8r's own tools, beside the ones that the dotfiles repo declares (see
    /// `dotfiles::builtin`). m8r always has them, so no settings file of m8r's says this but
    /// the tests' one: their installers come from the network, and no test runs one.
    #[serde(default = "yes")]
    pub builtin_tools: bool,
}

fn yes() -> bool {
    true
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

    /// The file that the tick that has a run in progress keeps locked. An update of the
    /// tools keeps it locked too, so that no run starts under it.
    #[must_use]
    pub fn lock_file(&self) -> PathBuf {
        self.data.join("run.lock")
    }

    /// The file that an update of the tools keeps locked, so that one runs at a time.
    #[must_use]
    pub fn update_lock_file(&self) -> PathBuf {
        self.data.join("update.lock")
    }

    /// The file that gets what the last update of the tools printed.
    #[must_use]
    pub fn update_file(&self) -> PathBuf {
        self.data.join("update.out")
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
