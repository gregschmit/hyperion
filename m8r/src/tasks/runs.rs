use loco_rs::prelude::*;

use crate::{
    dotfiles,
    models::{agent_session_turns, agent_task_runs},
    settings::Settings,
    views,
};

pub struct Runs;
#[async_trait]
impl Task for Runs {
    fn task(&self) -> TaskInfo {
        TaskInfo {
            name: "runs".to_string(),
            detail: "List the runs that aren't over, oldest first: each one's id, status, name \
                     and repo, and when it started. A command of the dotfiles repo that m8r \
                     runs by itself has a line with the id 0 while it's in progress, and so \
                     has an agent that answers in a session. `task output id:12` prints \
                     what a run prints."
                .to_string(),
        }
    }

    async fn run(&self, ctx: &AppContext, _vars: &task::Vars) -> Result<()> {
        let runs = agent_task_runs::Model::unfinished(&ctx.db).await?;
        let step = dotfiles::in_progress(&Settings::from_context(ctx)?);
        let answering = agent_session_turns::Model::running(&ctx.db).await?;
        if runs.is_empty() && !step && answering.is_empty() {
            println!("No run is in progress, and none waits.");
        }
        // A restart ends such a command as it ends a run. The host's `m8r restart` waits
        // for each line here that starts with an id, so it has a line in a run's form,
        // with the id that no run has.
        if step {
            println!("0\trunning\ta command of the dotfiles repo\t\t");
        }
        // A restart ends an agent that answers in a session too.
        for turn in answering {
            let started_at = views::time(&turn.created_at);
            println!(
                "0\trunning\tan answer in session {}\t\t{started_at}",
                turn.agent_session_id
            );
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
