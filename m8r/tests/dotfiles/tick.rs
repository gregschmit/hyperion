//! The tick and the tools: it updates them when a time of m8r's own task has come, as that
//! task's run, never while a run is in progress, and a run that waits starts after the
//! update.

use std::fs;

use chrono::{Duration, Utc};
use loco_rs::{boot::run_task, prelude::*};
use m8r::{
    app::App,
    models::{runs, settings as record, tasks},
    settings::Settings,
};
use serde_json::json;
use serial_test::serial;

use super::{account, open, read, settle, tool, update, Origin};
use crate::{
    support::{queue, Sandbox},
    terminals::Logged,
};

async fn tick(ctx: &AppContext) {
    let vars = loco_rs::task::Vars::default();
    let ticked = run_task::<App>(ctx, Some(&"tick".to_string()), &vars).await;
    ticked.unwrap();
}

/// Say that the last update of the tools ended `ago`.
async fn updated(db: &DatabaseConnection, ago: Duration) {
    let mut row = record::Model::get(db).await.unwrap().into_active_model();
    row.tools_updated_at = Set(Some((Utc::now() - ago).into()));
    row.update(db).await.unwrap();
}

/// What the file says for the schedule of m8r's own task, whose run updates the tools.
fn scheduled(schedule: &str) -> String {
    format!("[[tasks]]\nname = \"update tools\"\nschedule = \"{schedule}\"\n")
}

/// The runs of m8r's own task, the oldest first.
async fn updates(db: &DatabaseConnection) -> Vec<runs::Model> {
    let own = tasks::Model::keep_own(db).await.unwrap();
    let runs = runs::Entity::find()
        .filter(runs::Column::TaskId.eq(own.id))
        .order_by_asc(runs::Column::Id);
    runs.all(db).await.unwrap()
}

/// A sandbox whose account is m8r's own, with a dotfiles repo that's cloned and declares
/// the tool `alpha`, and with `head` for the start of its file: the keys of the file
/// itself, and then its tasks.
async fn managed(boot: &AppContext, name: &str, head: &str) -> (Sandbox, AppContext, Origin) {
    let sandbox = Sandbox::new(name);
    let origin = Origin::new(&sandbox);
    let marks = sandbox.path("marks");
    fs::create_dir_all(&marks).unwrap();
    fs::write(marks.join("alpha.signed"), "").unwrap();
    let file = format!("{head}\n{}", tool(&marks, "alpha"));
    origin.commit(&[("m8r.toml", &file)]);
    let mut ctx = sandbox.context(boot, "cat");
    ctx.config.settings.as_mut().unwrap()["managed"] = json!(true);
    settle(
        &ctx.db,
        &origin.bare.to_string_lossy(),
        &sandbox.path("git"),
    )
    .await;
    // The first update is before any tick.
    let account = account(&sandbox, boot, true);
    update(&ctx.db, &account).await;
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\n");
    (sandbox, ctx, origin)
}

#[tokio::test]
#[serial]
async fn a_tick_updates_the_tools_when_their_time_has_come() {
    let boot = boot_test::<App>().await.unwrap();
    let daily = scheduled("every day at 04:00");
    let (sandbox, ctx, origin) = managed(&boot.app_context, "tick-update", &daily).await;
    let db = &ctx.db;

    // The last update ended a moment ago: no time has come since.
    tick(&ctx).await;
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\n");
    assert_eq!(updates(db).await, []);

    // It ended two days ago, and the dotfiles changed since: the tick pulls them and
    // updates the tool, with nobody there.
    updated(db, Duration::days(2)).await;
    origin.commit(&[("new", "pulled by the tick")]);
    let before = Utc::now();
    tick(&ctx).await;
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\nupdate\n");
    assert_eq!(read(&sandbox, "git/dotfiles/new"), "pulled by the tick");
    let record = record::Model::get(db).await.unwrap();
    assert!(record.tools_updated_at.unwrap() >= before);
    let output = read(&sandbox, "data/update.out");
    assert!(output.contains("pull --ff-only"), "{output}");
    assert!(output.contains("alpha: update"), "{output}");
    assert_eq!(open(db).await, []);
    // The update is a run of m8r's own task: in no repo, with what the update printed.
    let runs = updates(db).await;
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    assert_eq!((run.name.as_str(), run.repo.as_str()), ("update tools", ""));
    assert_eq!((run.status.as_str(), run.error.as_str()), ("done", ""));
    assert_eq!(run.repo_id, None);
    assert!(run.started_at.is_some() && run.finished_at.is_some());
    assert!(run.output.contains("alpha: update"), "{}", run.output);
    assert!(
        run.output.ends_with("The update ended.\n"),
        "{}",
        run.output
    );
    // Its page read the update's file while it ran, and that link is gone.
    let settings = Settings::from_context(&ctx).unwrap();
    assert!(!settings.output_file(run.id).exists());
    // And not again at the next tick.
    tick(&ctx).await;
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\nupdate\n");
    assert_eq!(updates(db).await.len(), 1);

    // Where the account isn't m8r's, no tick updates anything.
    updated(db, Duration::days(2)).await;
    let unmanaged = sandbox.context(&boot.app_context, "cat");
    tick(&unmanaged).await;
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\nupdate\n");
    assert_eq!(updates(db).await.len(), 1);
}

#[tokio::test]
#[serial]
async fn run_on_the_own_task_updates_the_tools_at_the_next_tick() {
    let boot = boot_test::<App>().await.unwrap();
    let daily = scheduled("every day at 04:00");
    let (sandbox, ctx, _origin) = managed(&boot.app_context, "tick-update-run", &daily).await;
    let db = &ctx.db;
    let own = tasks::Model::keep_own(db).await.unwrap();

    // "Run" queues one run, however often someone asks.
    let params = runs::Params::default();
    let queued = tasks::Model::run(db, own.id, &params)
        .await
        .unwrap()
        .unwrap();
    let again = tasks::Model::run(db, own.id, &params)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].id, again[0].id);
    assert_eq!(queued[0].status, "queued");

    // No time has come, and the tick updates all the same: someone asked.
    tick(&ctx).await;
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\nupdate\n");
    let runs = updates(db).await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, "done", "{}", runs[0].error);

    // Where the account isn't m8r's, the run says why it updated nothing.
    tasks::Model::run(db, own.id, &params)
        .await
        .unwrap()
        .unwrap();
    let unmanaged = sandbox.context(&boot.app_context, "cat");
    tick(&unmanaged).await;
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\nupdate\n");
    let runs = updates(db).await;
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[1].status, "failed");
    assert!(
        runs[1]
            .error
            .starts_with("m8r updates the tools only where it manages its account"),
        "{}",
        runs[1].error
    );
}

#[tokio::test]
#[serial]
async fn the_log_has_a_line_for_the_start_and_the_end_of_an_update_that_a_tick_starts() {
    let boot = boot_test::<App>().await.unwrap();
    // The dotfiles' install command prints something, and fails.
    let file = format!(
        "install = \"echo what the install printed; exit 7\"\n\n{}",
        scheduled("every day at 04:00")
    );
    let (sandbox, ctx, origin) = managed(&boot.app_context, "tick-update-log", &file).await;
    let logged = Logged::start();
    // The log's lines about an update of the tools.
    let about = "An update of the tools";
    let of_updates = || {
        let log = logged.text();
        let lines = log.lines().filter(|line| line.contains(about));
        lines.map(str::to_string).collect::<Vec<_>>()
    };

    // No time has come: the tick updates nothing, and the log says nothing of an update.
    tick(&ctx).await;
    assert_eq!(of_updates(), Vec::<String>::new());

    // A time has come. Nobody sees this update, and the next one writes over what it
    // printed. So the log has a line for its start, and one for its end, with how many
    // steps failed.
    updated(&ctx.db, Duration::days(2)).await;
    tick(&ctx).await;
    let lines = of_updates();
    assert_eq!(lines.len(), 2, "{lines:?}");
    for (line, said) in lines.iter().zip([
        "An update of the tools started",
        "An update of the tools ended failed=1",
    ]) {
        assert!(line.contains(" INFO ") && line.ends_with(said), "{line}");
        // Nothing of what a command printed, and not the repo's address.
        assert!(!line.contains("what the install printed"), "{line}");
        assert!(!line.contains(&*origin.bare.to_string_lossy()), "{line}");
    }
    let output = read(&sandbox, "data/update.out");
    assert!(output.contains("what the install printed"), "{output}");
    // A step failed, so the run did: its page has what the update printed.
    let runs = updates(&ctx.db).await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, "failed");
    assert_eq!(
        runs[0].error,
        "1 of the update's steps failed. The errors of the tools say which."
    );
    assert!(runs[0].output.contains("what the install printed"));
}

#[tokio::test]
#[serial]
async fn a_tick_updates_nothing_while_the_own_task_is_off_or_has_no_schedule() {
    let boot = boot_test::<App>().await.unwrap();
    let off = "[[tasks]]\nname = \"update tools\"\nenabled = false\n";
    let (sandbox, ctx, origin) = managed(&boot.app_context, "tick-no-time", off).await;
    let db = &ctx.db;
    updated(db, Duration::days(30)).await;

    tick(&ctx).await;
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\n");
    let own = tasks::Model::keep_own(db).await.unwrap();
    assert!(!own.enabled);
    // The schedule that m8r starts the task with stays where the file says none.
    assert_eq!(own.schedule, tasks::UPDATE_TOOLS_SCHEDULE);

    // On, and with no schedule: only someone who asks updates. The checkout has the file
    // of the last update, so a person pulls this one.
    let marks = sandbox.path("marks");
    let file = format!(
        "{}enabled = true\n\n{}",
        scheduled(""),
        tool(&marks, "alpha")
    );
    origin.commit(&[("m8r.toml", &file)]);
    update(db, &account(&sandbox, &boot.app_context, true)).await;
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\nupdate\n");
    updated(db, Duration::days(30)).await;
    tick(&ctx).await;
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\nupdate\n");
    let own = tasks::Model::keep_own(db).await.unwrap();
    assert_eq!((own.enabled, own.schedule.as_str()), (true, ""));
    assert_eq!(updates(db).await, []);
}

#[tokio::test]
#[serial]
async fn a_tick_updates_daily_where_the_file_says_nothing_of_the_own_task() {
    let boot = boot_test::<App>().await.unwrap();
    let (sandbox, ctx, _origin) = managed(&boot.app_context, "tick-own-default", "").await;
    let db = &ctx.db;

    let own = tasks::Model::keep_own(db).await.unwrap();
    assert_eq!(own.schedule, tasks::UPDATE_TOOLS_SCHEDULE);
    assert!(own.enabled);

    updated(db, Duration::days(2)).await;
    tick(&ctx).await;
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\nupdate\n");
}

#[tokio::test]
#[serial]
async fn a_tick_never_updates_while_a_run_is_in_progress_and_a_run_waits_for_an_update() {
    let boot = boot_test::<App>().await.unwrap();
    let hourly = scheduled("0 * * * *");
    let (sandbox, ctx, _origin) = managed(&boot.app_context, "tick-update-and-runs", &hourly).await;
    let db = &ctx.db;
    updated(db, Duration::days(2)).await;
    // A run waits. Its command prints what the tool's commands have written by then.
    let log = sandbox.path("marks/alpha.log");
    let command = format!("cat > /dev/null; cat {}", log.display());
    let run = queue(db, "triage", &sandbox.repo().to_string_lossy(), &command).await;

    // Another tick has runs in progress: it holds the run lock. This one starts neither
    // the update nor the run.
    let settings = Settings::from_context(&ctx).unwrap();
    let other = fs::File::create(settings.lock_file()).unwrap();
    other.try_lock().unwrap();
    tick(&ctx).await;
    assert_eq!(read(&sandbox, "marks/alpha.log"), "install\n");
    assert_eq!(
        runs::Model::find(db, run.id).await.unwrap().status,
        "queued"
    );
    drop(other);

    // With no run in progress, the tick updates first, and starts the run after that: the
    // run sees what the update did.
    tick(&ctx).await;
    let run = runs::Model::find(db, run.id).await.unwrap();
    assert_eq!(run.status, "done", "{}", run.error);
    assert_eq!(run.output, "install\nupdate\n");
}
