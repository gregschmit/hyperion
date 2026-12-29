use std::{fs, time::Duration};

use loco_rs::prelude::*;

use crate::dotfiles::{self, Account, Way};

/// How often the task looks whether the runs have ended.
const WAIT: Duration = Duration::from_secs(1);

pub struct Update;
#[async_trait]
impl Task for Update {
    fn task(&self) -> TaskInfo {
        TaskInfo {
            name: "update".to_string(),
            detail: "Update the dotfiles and the tools that the dotfiles repo's m8r.toml \
                     declares, here in this terminal: pull the repo, run its install \
                     command, and install or update each tool.\nIt waits while a run is in \
                     progress. \"Update now\" on the Tools page runs this."
                .to_string(),
        }
    }

    async fn run(&self, ctx: &AppContext, _vars: &task::Vars) -> Result<()> {
        let account = Account::of(ctx)?;
        fs::create_dir_all(&account.settings.data)?;
        // An update changes what a run uses, so the two never work at the same time. This
        // lock is the ticks' own: while the update has it, no run starts.
        let lock = account.settings.lock_file();
        let mut said = false;
        let _running = loop {
            if let Some(lock) = super::tick::lock(&lock)? {
                break lock;
            }
            if !said {
                println!("A run is in progress. The update starts when it ends.");
                said = true;
            }
            tokio::time::sleep(WAIT).await;
        };
        let outcome = dotfiles::update(&ctx.db, &account, Way::Attended)
            .await?
            .map_err(|why| Error::string(&why))?;
        let failed = outcome.problems.len();
        if failed == 0 {
            return Ok(());
        }
        // The update printed what failed. This makes the task fail too, so that the
        // terminal's exit status says it.
        Err(Error::string(&format!(
            "{failed} of the update's steps failed"
        )))
    }
}
