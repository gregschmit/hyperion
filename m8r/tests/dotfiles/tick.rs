//! The tick and the dotfiles repo: it sets the account up before runs, runs the repo's
//! update before the runs that wait, and does neither while a run is in progress.

use std::fs;

use loco_rs::{boot::run_task, prelude::*};
use m8r::{
    app::App,
    models::{agent_task_runs, errors},
    settings::Settings,
};
use serde_json::json;
use serial_test::serial;

use super::{file, message, open, read, settle, Origin};
use crate::support::{queue, Sandbox};

async fn tick(ctx: &AppContext) {
    let vars = loco_rs::task::Vars::default();
    let ticked = run_task::<App>(ctx, Some(&"tick".to_string()), &vars).await;
    ticked.unwrap();
}

/// A sandbox whose account is m8r's own, with a dotfiles repo that isn't cloned yet. Its
/// install and its update each add a line to `marks/log`, and its update is `update`.
async fn managed(boot: &AppContext, name: &str, update: &str) -> (Sandbox, AppContext, Origin) {
    let sandbox = Sandbox::new(name);
    let origin = Origin::new(&sandbox);
    origin.say(&file(
        &sandbox,
        &format!(
            "install = \"echo install >> {{at}}/log\"\nupdate = \"{update}\"\n\
             auth_check = \"true\"\n"
        ),
    ));
    let mut ctx = sandbox.context(boot, "cat");
    ctx.config.settings.as_mut().unwrap()["managed"] = json!(true);
    settle(&ctx.db, &origin.source(), &sandbox.path("git")).await;
    (sandbox, ctx, origin)
}

/// A run that waits. Its command prints what the dotfiles' commands have written by then.
async fn waiting(sandbox: &Sandbox, db: &DatabaseConnection, name: &str) -> agent_task_runs::Model {
    let log = sandbox.path("marks/log");
    let command = format!("cat > /dev/null; cat {}", log.display());
    queue(db, name, &sandbox.repo().to_string_lossy(), &command).await
}

#[tokio::test]
#[serial]
async fn a_tick_sets_the_account_up_and_updates_before_the_runs_start() {
    let boot = boot_test::<App>().await.unwrap();
    let update = "echo update >> {at}/log";
    let (sandbox, ctx, _origin) = managed(&boot.app_context, "tick-dotfiles", update).await;
    let db = &ctx.db;

    // With nothing to run, a tick clones the dotfiles repo and runs its install. It runs
    // no update: the repo sees to that itself when a terminal starts.
    tick(&ctx).await;
    assert!(sandbox.path("git/dotfiles/.git").is_dir());
    assert_eq!(read(&sandbox, "marks/log"), "install\n");
    tick(&ctx).await;
    assert_eq!(read(&sandbox, "marks/log"), "install\n");
    assert_eq!(open(db).await, []);

    // A run waits: the tick runs the update first, and the run sees what it did.
    let run = waiting(&sandbox, db, "triage").await;
    tick(&ctx).await;
    let run = agent_task_runs::Model::find(db, run.id).await.unwrap();
    assert_eq!(run.status, "done", "{}", run.error);
    assert_eq!(run.output, "install\nupdate\n");
    // And again before the next run, each time: the command says whether it's due.
    let run = waiting(&sandbox, db, "review").await;
    tick(&ctx).await;
    let run = agent_task_runs::Model::find(db, run.id).await.unwrap();
    assert_eq!(run.output, "install\nupdate\nupdate\n");
    assert_eq!(open(db).await, []);

    // Where the account isn't m8r's, a tick runs neither, and the run starts.
    let unmanaged = sandbox.context(&boot.app_context, "cat");
    fs::remove_file(sandbox.path("git/dotfiles/.git/m8r-installed")).unwrap();
    let run = waiting(&sandbox, db, "audit").await;
    tick(&unmanaged).await;
    let run = agent_task_runs::Model::find(db, run.id).await.unwrap();
    assert_eq!(run.output, "install\nupdate\nupdate\n");
}

#[tokio::test]
#[serial]
async fn a_tick_runs_nothing_of_the_dotfiles_while_a_run_is_in_progress() {
    let boot = boot_test::<App>().await.unwrap();
    let update = "echo update >> {at}/log";
    let (sandbox, ctx, _origin) = managed(&boot.app_context, "tick-dotfiles-busy", update).await;
    let db = &ctx.db;
    let run = waiting(&sandbox, db, "triage").await;

    // Another tick has runs in progress: it holds the run lock. This one clones nothing,
    // installs nothing, updates nothing, and starts no run.
    let settings = Settings::from_context(&ctx).unwrap();
    fs::create_dir_all(&settings.data).unwrap();
    let other = fs::File::create(settings.lock_file()).unwrap();
    other.try_lock().unwrap();
    tick(&ctx).await;
    assert!(!sandbox.path("git/dotfiles").exists());
    assert_eq!(read(&sandbox, "marks/log"), "");
    assert_eq!(
        agent_task_runs::Model::find(db, run.id)
            .await
            .unwrap()
            .status,
        "queued"
    );
    drop(other);

    // With no run in progress, the tick does all of it in its order.
    tick(&ctx).await;
    let run = agent_task_runs::Model::find(db, run.id).await.unwrap();
    assert_eq!(run.status, "done", "{}", run.error);
    assert_eq!(run.output, "install\nupdate\n");
}

#[tokio::test]
#[serial]
async fn the_runs_start_all_the_same_after_an_update_that_fails() {
    let boot = boot_test::<App>().await.unwrap();
    let update = "echo update >> {at}/log; echo offline >&2; exit 4";
    let (sandbox, ctx, _origin) = managed(&boot.app_context, "tick-dotfiles-fails", update).await;
    let db = &ctx.db;
    let run = waiting(&sandbox, db, "triage").await;

    tick(&ctx).await;
    let run = agent_task_runs::Model::find(db, run.id).await.unwrap();
    assert_eq!(run.status, "done", "{}", run.error);
    assert_eq!(run.output, "install\nupdate\n");
    assert_eq!(
        message(db, errors::UPDATE).await,
        "The update command of the dotfiles repo failed before the runs started: it exited \
         with status 4: offline. The runs started all the same. To run it in a terminal, \
         open Tools, and choose Update."
    );
}
