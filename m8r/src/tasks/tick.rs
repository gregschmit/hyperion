use std::{
    fs::{self, File, TryLockError},
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use jiff::Zoned;
use loco_rs::prelude::*;
use tokio::task::JoinSet;

use crate::{
    dotfiles::{self, Account, Alone, Limits, Way},
    initializers::access,
    models::{
        errors, repos, runs, sessions, settings as record, sign_in_codes, tasks, watchlist_items,
        Checked,
    },
    prompts,
    settings::{self, Settings},
    stream::Printed,
    tools::{self, Apart, Stop},
};

/// How much m8r reads of what a run printed.
const OUTPUT_BYTES: u64 = 1024 * 1024;

/// How long the pages get to take a connection.
const PAGES_LIMIT: Duration = Duration::from_secs(3);

/// The scheduler runs this every minute, each time in a process of its own. m8r's tasks
/// are rows, not scheduler jobs, so this is where they're read.
pub struct Tick;
#[async_trait]
impl Task for Tick {
    fn task(&self) -> TaskInfo {
        TaskInfo {
            name: "tick".to_string(),
            detail: "Queue the tasks that are due, look at the repos and the tools, ask \
                     the forges about the watchlist, update the tools when their time has \
                     come, clone the repos that have no clone, and start the runs of the \
                     task that has waited the longest. The scheduler runs this every \
                     minute."
                .to_string(),
        }
    }

    async fn run(&self, ctx: &AppContext, _vars: &task::Vars) -> Result<()> {
        let settings = Settings::from_context(ctx)?;
        fs::create_dir_all(&settings.data)?;
        // The pages say so when this file gets old: the scheduler isn't running.
        fs::write(settings.tick_file(), "")?;

        // The pages raise this error when the ticks stop.
        errors::Model::clear(&ctx.db, errors::SCHEDULER).await?;
        let now = Zoned::now();
        watchlist_items::Model::clean_up(&ctx.db, &now).await?;
        errors::Model::check_setup(&ctx.db).await?;
        errors::Model::forget(&ctx.db).await?;
        sessions::Model::forget(&ctx.db).await?;
        sign_in_codes::Model::forget(&ctx.db).await?;
        repos::Model::check(&ctx.db, &settings).await?;

        queue_due(ctx, &now).await?;

        // One tick at a time talks to the forges and asks the tools: a slow answer mustn't
        // pile ticks up.
        let account = Account::of(ctx)?;
        if let Some(_checking) = lock(&settings.data.join("check.lock"))? {
            watchlist_items::Model::refresh(&ctx.db, &settings.shell).await?;
            check_api(ctx).await?;
            dotfiles::look(&ctx.db, &account, false).await?;
        }

        // The tick that has runs in progress holds this lock for as long as they take.
        let Some(_running) = lock(&settings.lock_file())? else {
            return Ok(());
        };
        // So nothing is running now, whatever the rows say.
        runs::Model::fail_running(&ctx.db, "m8r stopped while the run was in progress").await?;

        // From here on the tick runs commands, and one listener hears a stop of m8r for all
        // of them: one that comes between two commands ends the next one too.
        let stop = Stop::listen()?;

        // The tools update here, where no run is in progress and none starts: an update
        // changes what a run uses. It's the run of m8r's own task, and the runs that wait
        // start after it.
        let own = tasks::Model::keep_own(&ctx.db).await?;
        let record = record::Model::get(&ctx.db).await?;
        if dotfiles::updates(&record, &account) && dotfiles::due(&own, &record, &now) {
            runs::Model::queue_own(&ctx.db, &own).await?;
        }
        if let Some(run) = runs::Model::waiting_of(&ctx.db, own.id).await? {
            let alone = Alone {
                limits: Limits::default(),
                stop: stop.clone(),
            };
            // m8r was told to stop, so nothing more starts.
            if update(ctx, &account, run, alone).await? || stop.came() {
                return Ok(());
            }
        }

        // A repo whose clone isn't there gets it here, for the same reason: no run starts in
        // half a clone. The runs that wait start after it.
        repos::Model::clone_missing(&ctx.db, &settings, &mut stop.clone()).await?;
        if stop.came() {
            return Ok(());
        }

        // One task's runs start together, one in each of its repos. Another task's
        // wait for a later tick, and so does a second run of this one in a repo, so two
        // runs never work in the same clone at once.
        // They all get one look at the settings record: with a `repos_dir` that changed
        // between two looks, two of them could start in one clone.
        let record = Arc::new(record);
        let mut running = JoinSet::new();
        for run in runs::Model::next_batch(&ctx.db).await? {
            running.spawn(execute(
                ctx.clone(),
                settings.clone(),
                record.clone(),
                run,
                stop.clone(),
            ));
        }
        // Each run is on its own: one that goes wrong doesn't end the others.
        let mut ended = Ok(());
        while let Some(run) = running.join_next().await {
            if let Err(err) = run.map_err(Error::wrap).and_then(|run| run) {
                ended = Err(err);
            }
        }
        ended
    }
}

/// Take the lock file at `path`, or nothing if another process holds it. The lock goes when
/// the file is dropped, or when the process dies.
pub(crate) fn lock(path: &Path) -> Result<Option<File>> {
    // The file keeps its time, which says since when a lock is held (see `dotfiles::lock`).
    let file = File::options().create(true).append(true).open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(err)) => Err(err.into()),
    }
}

/// Run the update of the tools as `run`, the run of m8r's own task: its page shows what
/// the update prints as it comes, and keeps it. A step that failed makes the run one that
/// failed, and the errors of the tools say what did. True: m8r was told to stop.
async fn update(
    ctx: &AppContext,
    account: &Account,
    run: runs::Model,
    alone: Alone,
) -> Result<bool> {
    let started = run.into_active_model().started_own(&ctx.db).await;
    let Some(run) = still_there(started)? else {
        return Ok(false);
    };
    // The update writes its own file. The run's page reads the run's, which is that one
    // for as long as the update takes.
    let printed = account.settings.output_file(run.id);
    let _ = fs::remove_file(&printed);
    let _ = std::os::unix::fs::symlink(account.settings.update_file(), &printed);
    let updated = dotfiles::update(&ctx.db, account, Way::Unattended(alone)).await;
    let output = read_start(&account.settings.update_file());
    let _ = fs::remove_file(&printed);
    let (stopped, problem) = match updated {
        Ok(Ok(outcome)) if outcome.stopped => (true, Some("m8r stopped".to_string())),
        Ok(Ok(outcome)) => match outcome.problems.len() {
            0 => (false, None),
            failed => (
                false,
                Some(format!(
                    "{failed} of the update's steps failed. The errors of the tools say which."
                )),
            ),
        },
        // No update started, so the file has the one before.
        Ok(Err(why)) => {
            let failed = run
                .into_active_model()
                .finished(&ctx.db, runs::Status::Failed, String::new(), why)
                .await;
            return still_there(failed).map(|_| false);
        }
        Err(err) => (false, Some(format!("m8r couldn't update the tools: {err}"))),
    };
    let status = if problem.is_some() {
        runs::Status::Failed
    } else {
        runs::Status::Done
    };
    let finished = run
        .into_active_model()
        .finished(&ctx.db, status, output, problem.unwrap_or_default())
        .await;
    still_there(finished).map(|_| stopped)
}

/// Queue the runs of each task whose time has come: one for each of its repos. A time asks
/// for nothing of its own, so they have no prompt. m8r's own task isn't one of these: its
/// run is due by when the tools were last updated (see `dotfiles::due`).
async fn queue_due(ctx: &AppContext, now: &Zoned) -> Result<()> {
    for (task, repos) in tasks::Model::list(&ctx.db).await? {
        if task.is_due(now) && !task.is_own() {
            runs::Model::queue(&ctx.db, &task, &repos, "").await?;
        }
    }
    Ok(())
}

/// See whether a run can reach m8r's API: a tick runs as the same user, on the same host. If
/// it can't, an agent can't change the watchlist, and nothing else would say so.
async fn check_api(ctx: &AppContext) -> Result<()> {
    let address = (
        settings::local_host(ctx),
        u16::try_from(ctx.config.server.port).unwrap_or_default(),
    );
    let connection = tokio::net::TcpStream::connect(address);
    let problem = match tokio::time::timeout(PAGES_LIMIT, connection).await {
        Ok(Ok(_)) => None,
        Ok(Err(err)) => Some(err.to_string()),
        Err(_) => Some("no answer in time".to_string()),
    };
    let message = problem.map(|problem| {
        format!(
            "A run can't reach m8r's API at {}, so its agent can't change the watchlist: \
             {problem}. The pages are down, or they don't listen there.",
            settings::local_url(ctx)
        )
    });
    Ok(errors::Model::set(&ctx.db, errors::API, message.as_deref()).await?)
}

/// Run one queued run from start to end, and record how it went. A `stop` of m8r ends it.
async fn execute(
    ctx: AppContext,
    settings: Settings,
    record: Arc<record::Model>,
    run: runs::Model,
    mut stop: Stop,
) -> Result<()> {
    let ctx = &ctx;
    let (task, repo, dir, input) = match prepare(ctx, &record, &run).await? {
        Ok(ready) => ready,
        Err(why) => {
            let failed = run
                .into_active_model()
                .finished(&ctx.db, runs::Status::Failed, String::new(), why)
                .await;
            return still_there(failed).map(|_| ());
        }
    };
    // m8r was told to stop before this run started, at any time since the tick began to
    // listen. The run stays queued.
    if stop.came() {
        return Ok(());
    }
    let started = run
        .into_active_model()
        .started(&ctx.db, &task, &repo, input.clone())
        .await;
    let Some(run) = still_there(started)? else {
        return Ok(());
    };

    // What m8r's part of the prompt tells the agent to use (see `prompts`). The token ends
    // with the run.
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
            access::run_token(ctx, run.id, limit.as_secs() + 60)?,
        ),
    ];
    // `task output` reads this file while the run is in progress.
    let printed = settings.output_file(run.id);
    let end = match File::create(&printed) {
        Ok(output) => {
            let apart = Apart {
                output: &output,
                limit,
                most: None,
                stop: &mut stop,
            };
            tools::run_command(&settings.shell, &run.command, &dir, &input, apart, &env).await
        }
        Err(err) => Err(err),
    };
    let output = match Printed::read_file(&printed) {
        // The report of an agent that printed a stream is its answer, and not lines of JSON.
        Some(Printed::Stream(stream)) => stream.report(),
        _ => read_start(&printed),
    };

    let problem = match end {
        Ok(end) => end.problem(limit),
        Err(err) => Some(format!("m8r couldn't start the command: {err}")),
    };
    let status = if problem.is_some() {
        runs::Status::Failed
    } else {
        runs::Status::Done
    };
    run.into_active_model()
        .finished(&ctx.db, status, output, problem.unwrap_or_default())
        .await?;
    // Only now: until the run's row has the report, the file is all there is of it.
    let _ = fs::remove_file(&printed);
    Ok(())
}

/// The run as `saved` left it. None when its row is gone: someone removed the run while this
/// tick got it ready, so there's nothing to start, and nothing to fail.
fn still_there(saved: ModelResult<runs::Model>) -> Result<Option<runs::Model>> {
    match saved {
        Err(ModelError::DbErr(DbErr::RecordNotUpdated)) => Ok(None),
        saved => Ok(Some(saved?)),
    }
}

/// The run's task and its repo as they are now, the directory of the repo's clone with the
/// settings `record`, and its input: the task's prompt compiled, with the run's own, which
/// the command gets on stdin. Or why the run can't start.
async fn prepare(
    ctx: &AppContext,
    record: &record::Model,
    run: &runs::Model,
) -> Result<Checked<(tasks::Model, repos::Model, PathBuf, String)>> {
    let Some(task_id) = run.task_id else {
        return Ok(Err(
            "The run's task was removed before the run started.".to_string()
        ));
    };
    let Some(repo_id) = run.repo_id else {
        return Ok(Err(
            "The run's repo was removed before the run started.".to_string()
        ));
    };
    let (task, repos) = tasks::Model::find(&ctx.db, task_id).await?;
    // A change to the task drops its runs that wait in a repo that it leaves. This is for a
    // run that was queued at that same moment: the task's command never starts in a repo
    // that isn't the task's.
    let Some(repo) = repos.into_iter().find(|repo| repo.id == repo_id) else {
        return Ok(Err(
            "The run's task stopped running in this repo before the run started.".to_string(),
        ));
    };
    let dir = repo.dir(record);
    if !dir.is_dir() {
        return Ok(Err(format!("{} isn't a directory.", dir.display())));
    }
    let compiled = prompts::compile(
        &ctx.db,
        Some(&repo),
        task.items(),
        &task.action,
        task.max_items(),
        &task.prompt,
        &run.prompt,
    )
    .await?;
    Ok(compiled.map(|input| (task, repo, dir, input)))
}

/// The start of what the run printed: all of it, unless it's huge.
fn read_start(path: &Path) -> String {
    let mut bytes = Vec::new();
    if let Ok(file) = File::open(path) {
        let _ = file.take(OUTPUT_BYTES).read_to_end(&mut bytes);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}
