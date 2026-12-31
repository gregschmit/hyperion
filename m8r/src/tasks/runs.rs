use loco_rs::prelude::*;

use crate::{dotfiles, models::runs, settings::Settings, views};

pub struct Runs;
#[async_trait]
impl Task for Runs {
    fn task(&self) -> TaskInfo {
        TaskInfo {
            name: "runs".to_string(),
            detail: "List the runs that aren't over, oldest first: each one's id, status, name \
                     and repo, and when it started. A command of the dotfiles repo that m8r \
                     runs by itself has a line with the id 0 while it's in progress. `task \
                     output id:12` prints what one prints."
                .to_string(),
        }
    }

    async fn run(&self, ctx: &AppContext, _vars: &task::Vars) -> Result<()> {
        let runs = runs::Model::unfinished(&ctx.db).await?;
        let step = dotfiles::in_progress(&Settings::from_context(ctx)?);
        if runs.is_empty() && !step {
            println!("No run is in progress, and none waits.");
        }
        // A restart ends such a command as it ends a run. The host's `m8r restart` waits
        // for each line here that starts with an id, so it has a line in a run's form,
        // with the id that no run has.
        if step {
            println!("0\trunning\ta command of the dotfiles repo\t\t");
        }
        for run in runs {
            // Blank for a run that waits.
            let started_at = run.started_at.as_ref().map(views::time).unwrap_or_default();
            println!(
                "{}\t{}\t{}\t{}\t{started_at}",
                run.id, run.status, run.name, run.repo
            );
        }
        Ok(())
    }
}
