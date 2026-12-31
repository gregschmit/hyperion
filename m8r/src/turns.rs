//! The turns that are in progress: each is a session's agent that answers a prompt.
//!
//! A run waits for a tick. A turn doesn't: someone is there and waits for the answer. So
//! the pages' process starts the agent at once, and keeps it until it's over (see `Turns`).
//! The turns end with that process, and it fails the ones that it finds in progress when it
//! starts (see `agent_session_turns::Model::fail_running`).
//!
//! An agent starts as a run's does: one line for the login shell, with its input on stdin,
//! and what it prints goes to a file of the data directory, which the session's page reads
//! as it grows (see `follow`).

use std::{
    collections::HashMap,
    fs::{self, File},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use loco_rs::prelude::*;
use tokio::sync::watch;

use crate::{
    initializers::access,
    models::{
        agent_session_turns::{self as turns, Status, M8R_STOPPED},
        agent_sessions as sessions, repos, settings as record, Checked,
    },
    settings::{self, Settings},
    stream::{self, Printed},
    tools::{self, Apart, End, Stop},
};

/// The turns that the pages' process has in progress. A clone has the same ones.
#[derive(Clone, Default)]
pub struct Turns(Arc<Mutex<Kept>>);

#[derive(Default)]
struct Kept {
    /// What stops each turn's agent, by the turn's id, and what says that the turn is over.
    turns: HashMap<i64, Turn>,
    /// The pages stop: `stop_all` stopped the agents, and none starts after it.
    stopped: bool,
}

struct Turn {
    stop: watch::Sender<bool>,
    over: watch::Receiver<bool>,
}

impl Turns {
    /// The ones of the process that `ctx` is of.
    ///
    /// # Errors
    /// When m8r started without them: only a process that serves the pages has them.
    pub fn of(ctx: &AppContext) -> Result<Self> {
        ctx.shared_store
            .get::<Self>()
            .ok_or_else(|| Error::string("m8r starts no agent for a session in this process"))
    }

    fn kept(&self) -> MutexGuard<'_, Kept> {
        // The list is whole whatever stopped the last one to hold it.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Start the agent for `turn` of `session`, which is in progress by its row. It goes on
    /// after this gives back, and records how it went. If it can't start, the turn fails
    /// with why, and that's what this gives.
    ///
    /// # Errors
    /// When a query fails, or m8r's settings are missing.
    pub async fn start(
        &self,
        ctx: &AppContext,
        session: &sessions::Model,
        turn: turns::Model,
    ) -> Result<Checked<()>> {
        let settings = Settings::from_context(ctx)?;
        let dir = match place(ctx, session).await? {
            Ok(dir) => dir,
            Err(why) => return fail(ctx, turn, why).await,
        };
        let (stop, stopped) = Stop::given();
        let (tell_over, over) = watch::channel(false);
        let pages_stop = {
            let mut kept = self.kept();
            if !kept.stopped {
                kept.turns.insert(turn.id, Turn { stop, over });
            }
            kept.stopped
        };
        if pages_stop {
            return fail(ctx, turn, M8R_STOPPED.to_string()).await;
        }
        let (ctx, turns, session_id) = (ctx.clone(), self.clone(), session.id);
        tokio::spawn(async move {
            let id = turn.id;
            let answered = turns
                .answer(&ctx, &settings, session_id, turn, &dir, stopped)
                .await;
            if let Err(err) = answered {
                tracing::error!(turn = id, err = err.to_string(), "a turn didn't end well");
            }
            turns.kept().turns.remove(&id);
            let _ = tell_over.send(true);
        });
        Ok(Ok(()))
    }

    /// Whether this process has turn `id` in progress.
    #[must_use]
    pub fn has(&self, id: i64) -> bool {
        self.kept().turns.contains_key(&id)
    }

    /// Stop the agent of turn `id`, and wait until the turn is over. False when this process
    /// has no such turn in progress.
    pub async fn stop(&self, id: i64) -> bool {
        let over = {
            let kept = self.kept();
            let Some(turn) = kept.turns.get(&id) else {
                return false;
            };
            let _ = turn.stop.send(true);
            turn.over.clone()
        };
        wait(over).await;
        true
    }

    /// The pages stop: stop every agent, and wait for each turn to record that. None starts
    /// after this.
    pub async fn stop_all(&self) {
        let over: Vec<_> = {
            let mut kept = self.kept();
            kept.stopped = true;
            kept.turns
                .values()
                .map(|turn| {
                    let _ = turn.stop.send(true);
                    turn.over.clone()
                })
                .collect()
        };
        for over in over {
            wait(over).await;
        }
    }

    /// Run the turn's agent from start to end, and record how it went.
    async fn answer(
        &self,
        ctx: &AppContext,
        settings: &Settings,
        session_id: i64,
        turn: turns::Model,
        dir: &std::path::Path,
        mut stop: Stop,
    ) -> Result<()> {
        // What m8r's part of the prompt tells the agent to use (see `prompts`). The token
        // ends with the turn.
        let limit = settings.run_limit();
        let env = [
            ("M8R_URL", settings::local_url(ctx)),
            (
                "M8R_ARTIFACT",
                std::env::current_dir()?
                    .join("bin/artifact")
                    .to_string_lossy()
                    .into_owned(),
            ),
            (
                "M8R_TOKEN",
                access::turn_token(ctx, turn.id, limit.as_secs() + 60)?,
            ),
        ];
        let printed = settings.turn_file(turn.id);
        fs::create_dir_all(&settings.data)?;
        let end = match File::create(&printed) {
            Ok(output) => {
                let apart = Apart {
                    output: &output,
                    limit,
                    most: None,
                    stop: &mut stop,
                };
                let (shell, line) = (&settings.shell, &turn.command);
                tools::run_command(shell, line, dir, &turn.input, apart, &env).await
            }
            Err(err) => Err(err),
        };
        // The tool's name for the talk, which the next turn takes it up by. A tool says it
        // first, so a turn that failed later has it too.
        if let Some(conversation) = stream::conversation(&printed) {
            sessions::Model::talk_is(&ctx.db, session_id, &conversation).await?;
        }
        let output = match Printed::read_file(&printed) {
            // Every step, as the page showed them while they came.
            Some(Printed::Stream(stream)) if !stream.steps.is_empty() => stream.markdown(),
            Some(Printed::Stream(stream)) => stream.report(),
            _ => stream::text_start(&printed),
        };
        let pages_stop = self.kept().stopped;
        let (status, error) = match end {
            // The pages stop, or someone stopped the agent.
            Ok(End::Interrupted) if pages_stop => (Status::Failed, M8R_STOPPED.into()),
            Ok(End::Interrupted) => (Status::Stopped, String::new()),
            Ok(End::TimedOut) => (
                Status::Failed,
                format!(
                    "The agent passed the time limit of {} minutes.",
                    limit.as_secs() / 60
                ),
            ),
            Ok(end) => match end.problem(limit) {
                Some(problem) => (Status::Failed, sentence(&problem)),
                None => (Status::Done, String::new()),
            },
            Err(err) => (
                Status::Failed,
                format!("m8r couldn't start the agent: {err}"),
            ),
        };
        let finished = turn
            .into_active_model()
            .finished(&ctx.db, status, output, error)
            .await;
        // Only now: until the turn's row has the answer, the file is all there is of it.
        let _ = fs::remove_file(&printed);
        match finished {
            // Someone removed the session's agent under the turn, and the turn with it.
            Err(ModelError::DbErr(DbErr::RecordNotUpdated)) => Ok(()),
            finished => Ok(finished.map(|_| ())?),
        }
    }
}

/// `text` as a sentence of its own.
fn sentence(text: &str) -> String {
    let mut letters = text.chars();
    let first = letters.next().map(|first| first.to_uppercase().to_string());
    format!("{}{}.", first.unwrap_or_default(), letters.as_str())
}

/// Wait until a turn says that it's over.
async fn wait(mut over: watch::Receiver<bool>) {
    // An error is the turn's task gone, which is over too.
    let _ = over.wait_for(|over| *over).await;
}

/// The turn can't start: it's over, with `why`.
async fn fail(ctx: &AppContext, turn: turns::Model, why: String) -> Result<Checked<()>> {
    let failed = turn.into_active_model();
    failed
        .finished(&ctx.db, Status::Failed, String::new(), why.clone())
        .await?;
    Ok(Err(why))
}

/// Where the session's agent works: the clone of its repo, or the account's home. Or why it
/// has no place.
async fn place(ctx: &AppContext, session: &sessions::Model) -> Result<Checked<PathBuf>> {
    let dir = match session.repo_id {
        Some(id) => {
            let record = record::Model::get(&ctx.db).await?;
            repos::Model::find(&ctx.db, id).await?.dir(&record)
        }
        None => record::home(),
    };
    if !dir.is_dir() {
        return Ok(Err(format!("{} isn't a directory.", dir.display())));
    }
    Ok(Ok(dir))
}
