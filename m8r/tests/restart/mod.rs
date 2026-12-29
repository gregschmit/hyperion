//! "Restart m8r": the pages' process ends when it's asked to, and never under a run.
//! `tests/account` asks through the page, and sees the process end.

use std::{
    fs::{self, File, TryLockError},
    time::Duration,
};

use loco_rs::{boot::ServeParams, prelude::*};
use m8r::{
    app::App,
    dotfiles,
    models::settings::{self as record, Changes, Limit},
    restart::{Pending, Restart},
    settings::Settings,
    terminals::Terminals,
};
use serde_json::json;
use serial_test::serial;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};

use crate::{
    support::{queue, start, Sandbox},
    terminals::shell,
};

/// How long something gets on a machine that's busy with other work.
const LIMIT: Duration = Duration::from_secs(60);

/// The settings of a place where m8r manages its account, with the sandbox's data directory.
fn managed(sandbox: &Sandbox, ctx: &AppContext) -> Settings {
    let mut settings = Settings::from_context(&sandbox.context(ctx, "cat")).unwrap();
    settings.managed = true;
    settings
}

/// A connection to the pages at `port`, once they listen.
async fn connect(port: u16) -> TcpStream {
    let connected = async {
        loop {
            if let Ok(stream) = TcpStream::connect(("127.0.0.1", port)).await {
                return stream;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let connected = tokio::time::timeout(LIMIT, connected).await;
    connected.expect("the pages don't listen")
}

/// How the pages at `port` answer a look at `path`: the first line.
async fn status(port: u16, path: &str) -> String {
    let mut stream = connect(port).await;
    let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
    answer.lines().next().unwrap_or_default().to_string()
}

#[tokio::test]
#[serial]
async fn a_restart_is_refused_while_a_run_is_in_progress() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = &boot.app_context;
    let db = &ctx.db;
    let sandbox = Sandbox::new("restart-ask");
    let settings = managed(&sandbox, ctx);
    let restart = Restart::default();
    let taken = || {
        let lock = File::create(settings.lock_file()).unwrap();
        matches!(lock.try_lock(), Err(TryLockError::WouldBlock))
    };

    // Where m8r manages no account, nothing would start it again. It doesn't end, and it
    // writes nothing.
    let mut not_managed = settings.clone();
    not_managed.managed = false;
    assert_eq!(
        restart.ask(db, &not_managed).await.unwrap().unwrap_err(),
        "m8r restarts itself only where it manages its account (M8R_MANAGED). Here, nothing \
         would start it again."
    );
    assert!(!restart.is_asked());
    assert!(!settings.data.exists());

    // A tick holds the run lock for as long as its runs take. One run, and then two.
    fs::create_dir_all(&settings.data).unwrap();
    let tick = File::create(settings.lock_file()).unwrap();
    tick.try_lock().unwrap();
    assert_eq!(
        restart.ask(db, &settings).await.unwrap().unwrap_err(),
        "A run or an update of the tools is in progress, and a restart would end it. \
         Restart m8r when nothing is in progress."
    );
    let review = start(db, queue(db, "review", "/a", "cat").await, "p").await;
    assert_eq!(
        restart.ask(db, &settings).await.unwrap().unwrap_err(),
        format!(
            "Run {} (review) is in progress, and a restart would end it. Restart m8r when \
             nothing is in progress.",
            review.id
        )
    );
    let triage = start(db, queue(db, "triage", "/b", "cat").await, "p").await;
    assert_eq!(
        restart.ask(db, &settings).await.unwrap().unwrap_err(),
        format!(
            "Runs {} (review), {} (triage) are in progress, and a restart would end them. \
             Restart m8r when nothing is in progress.",
            review.id, triage.id
        )
    );
    assert!(!restart.is_asked());

    // The tick is over. A row that still says so keeps nothing: the lock is what's true.
    drop(tick);
    assert!(!taken());
    assert_eq!(restart.ask(db, &settings).await.unwrap(), Ok(()));
    assert!(restart.is_asked());
    // From now until the process ends, the pages hold the lock: no tick starts a run that
    // the restart would end.
    assert!(taken());
    // To ask again is to have asked, for every holder of the restart.
    assert_eq!(restart.ask(db, &settings).await.unwrap(), Ok(()));
    assert!(restart.clone().is_asked());
    assert!(taken());
    // The lock goes with the process, and not with the app's context, which goes sooner: a
    // tick that a scheduler in this process started still finds it taken.
    drop(restart);
    assert!(taken());
}

#[tokio::test]
#[serial]
async fn a_restart_is_refused_while_a_command_of_a_tool_is_in_progress() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("restart-tool");
    let settings = managed(&sandbox, &boot.app_context);
    let restart = Restart::default();

    // A tool's Install or Update from its button runs in a terminal, which a restart
    // ends. It holds the lock of the tools' updates, and no run lock: runs go on under it.
    let command = dotfiles::lock(&settings).unwrap().unwrap();
    assert_eq!(
        restart.ask(db, &settings).await.unwrap().unwrap_err(),
        "A run or an update of the tools is in progress, and a restart would end it. \
         Restart m8r when nothing is in progress."
    );
    assert!(!restart.is_asked());
    // The pages took no run lock for a restart that they refused.
    let run_lock = File::create(settings.lock_file()).unwrap();
    assert!(run_lock.try_lock().is_ok());
    drop(run_lock);

    // The command ends, and the restart comes.
    drop(command);
    assert_eq!(restart.ask(db, &settings).await.unwrap(), Ok(()));
    assert!(restart.is_asked());
}

#[tokio::test]
#[serial]
async fn a_save_under_a_command_of_a_tool_waits_for_the_restart() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("restart-save-tool");
    // A place where m8r manages its account.
    let mut ctx = sandbox.context(&boot.app_context, "cat");
    ctx.config.settings.as_mut().unwrap()["managed"] = json!(true);
    let settings = Settings::from_context(&ctx).unwrap();
    let restart = Restart::default();

    // A tool's Install works in its terminal, and holds the lock of the tools' updates.
    let command = dotfiles::lock(&settings).unwrap().unwrap();
    let limit = Changes {
        memory_limit_gb: Some(Some(Limit::Number(8))),
        ..Changes::default()
    };
    let saved = record::Model::change(db, None, limit).await;
    let saved = saved.unwrap().unwrap();
    assert!(saved.needs_restart);
    // The record has the change, and its restart waits as it does under a run: m8r stays
    // up, and the terminal with it.
    let pending = restart.after_save(&ctx, &saved).await;
    assert_eq!(pending.unwrap(), Pending::Waits);
    assert!(!restart.is_asked());
    let run_lock = File::create(settings.lock_file()).unwrap();
    assert!(run_lock.try_lock().is_ok());
    drop(run_lock);

    // The command ends. The change still waits, for the Restart button, which works now.
    drop(command);
    assert_eq!(restart.pending(), Pending::Waits);
    assert_eq!(restart.ask(db, &settings).await.unwrap(), Ok(()));
    assert_eq!(restart.pending(), Pending::Now);
}

#[tokio::test]
#[serial]
async fn a_save_that_changes_what_a_start_applies_asks_for_the_restart() {
    let boot = boot_test::<App>().await.unwrap();
    let db = &boot.app_context.db;
    let sandbox = Sandbox::new("restart-save");
    // A place where m8r manages its account.
    let mut ctx = sandbox.context(&boot.app_context, "cat");
    ctx.config.settings.as_mut().unwrap()["managed"] = json!(true);
    let settings = Settings::from_context(&ctx).unwrap();
    let not_managed = &boot.app_context;
    let save = |changes: Changes| async {
        let saved = record::Model::change(db, None, changes).await;
        saved.unwrap().unwrap()
    };
    let username = |name: &str| Changes {
        username: Some(name.to_string()),
        ..Changes::default()
    };
    let fqdn = |name: &str| Changes {
        fqdn: Some(name.to_string()),
        ..Changes::default()
    };
    let memory_limit_gb = |limit: Option<i64>| Changes {
        memory_limit_gb: Some(limit.map(Limit::Number)),
        ..Changes::default()
    };
    // The page sends each field, changed or not: these change another field only.
    let other = |repos_dir: &str| Changes {
        repos_dir: Some(repos_dir.to_string()),
        fqdn: Some("m8r.example.com".to_string()),
        ..Changes::default()
    };

    // Where m8r manages no account, nothing reads what a start applies: no save restarts
    // m8r, and none waits.
    let restart = Restart::default();
    for change in [
        username("dev"),
        fqdn("m8r.example.com"),
        memory_limit_gb(Some(8)),
    ] {
        let saved = save(change).await;
        assert!(saved.needs_restart);
        let pending = restart.after_save(not_managed, &saved).await;
        assert_eq!(pending.unwrap(), Pending::No);
    }
    assert_eq!(restart.pending(), Pending::No);
    assert!(!settings.data.exists());

    // A tick holds the run lock: m8r stays up, and the change waits. Each of the three
    // fields that a start applies does that, and a save of another field doesn't.
    fs::create_dir_all(&settings.data).unwrap();
    let tick = File::create(settings.lock_file()).unwrap();
    tick.try_lock().unwrap();
    for change in [
        username("next-name"),
        fqdn("next.example.com"),
        memory_limit_gb(None),
    ] {
        let restart = Restart::default();
        let saved = save(other("/srv/clones")).await;
        let pending = restart.after_save(&ctx, &saved).await;
        assert_eq!(pending.unwrap(), Pending::No);
        let saved = save(other("~/git")).await;
        assert!(!saved.needs_restart);

        let saved = save(change.clone()).await;
        let pending = restart.after_save(&ctx, &saved).await;
        assert_eq!(pending.unwrap(), Pending::Waits, "{change:?}");
        // It waits for every holder of the restart, as the page and the API are.
        assert_eq!(restart.clone().pending(), Pending::Waits);
        assert!(!restart.is_asked());
        save(fqdn("m8r.example.com")).await;
    }

    // The tick is over, and a change still waits. A save of another field restarts nothing
    // for it: that's for the developer to do, with the Restart button.
    let restart = Restart::default();
    let saved = save(memory_limit_gb(Some(16))).await;
    let pending = restart.after_save(&ctx, &saved).await;
    assert_eq!(pending.unwrap(), Pending::Waits);
    drop(tick);
    let saved = save(other("/srv/clones")).await;
    let pending = restart.after_save(&ctx, &saved).await;
    assert_eq!(pending.unwrap(), Pending::Waits);
    assert!(!restart.is_asked());

    // No run is in progress: a save that changes one of the three restarts m8r at once.
    // That's so for a change back to what the record had at the start too: what the process
    // runs with is what was read when it started, which the record doesn't prove.
    let saved = save(memory_limit_gb(Some(8))).await;
    let pending = restart.after_save(&ctx, &saved).await;
    assert_eq!(pending.unwrap(), Pending::Now);
    assert!(restart.is_asked());
    assert_eq!(restart.pending(), Pending::Now);
    // The pages hold the run lock from then on, as after the Restart button. Every save
    // from then on gets the same answer: m8r is on its way out.
    let lock = File::create(settings.lock_file()).unwrap();
    assert!(matches!(lock.try_lock(), Err(TryLockError::WouldBlock)));
    let saved = save(other("~/git")).await;
    let pending = restart.after_save(&ctx, &saved).await;
    assert_eq!(pending.unwrap(), Pending::Now);
}

#[tokio::test]
#[serial]
async fn the_pages_end_when_a_restart_is_asked_for() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = boot.app_context.clone();
    let sandbox = Sandbox::new("restart-serve");
    let settings = managed(&sandbox, &ctx);
    let port = sandbox.closed_port();
    // Open connections get a long time, and none is open: the pages end at once.
    let restart = Restart::new(LIMIT * 10);
    let serving = tokio::spawn({
        let (restart, ctx, router) = (restart.clone(), ctx.clone(), boot.router.unwrap());
        let params = ServeParams {
            port: port.into(),
            binding: "127.0.0.1".to_string(),
        };
        async move { restart.serve::<App>(router, &ctx, &params).await }
    });

    // The pages answer: here, that they want a session.
    assert_eq!(status(port, "/settings").await, "HTTP/1.1 401 Unauthorized");
    assert!(!serving.is_finished());

    restart.ask(&ctx.db, &settings).await.unwrap().unwrap();
    let ended = tokio::time::timeout(LIMIT, serving).await;
    ended
        .expect("the pages didn't end")
        .unwrap()
        .expect("the pages ended with an error");
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
}

#[tokio::test]
#[serial]
async fn a_restart_ends_the_terminals() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = boot.app_context.clone();
    let sandbox = Sandbox::new("restart-terminals");
    let settings = managed(&sandbox, &ctx);
    let port = sandbox.closed_port();
    let restart = Restart::new(LIMIT * 10);
    let serving = tokio::spawn({
        let (restart, ctx, router) = (restart.clone(), ctx.clone(), boot.router.unwrap());
        let params = ServeParams {
            port: port.into(),
            binding: "127.0.0.1".to_string(),
        };
        async move { restart.serve::<App>(router, &ctx, &params).await }
    });
    assert_eq!(status(port, "/settings").await, "HTTP/1.1 401 Unauthorized");
    // A shell that waits for someone to type.
    let terminals = Terminals::of(&ctx).unwrap();
    let terminal = terminals.open(&shell(&sandbox), "kept", "").unwrap();
    assert_eq!(terminal.ended(), None);

    restart.ask(&ctx.db, &settings).await.unwrap().unwrap();
    let ended = tokio::time::timeout(LIMIT, serving).await;
    ended
        .expect("the pages didn't end")
        .unwrap()
        .expect("the pages ended with an error");
    // The pages stopped as they do when they're told to: no shell is left behind.
    assert!(terminal.ended().is_some());
    assert!(terminals.list().is_empty());
}

#[tokio::test]
#[serial]
async fn a_connection_that_stays_open_holds_no_restart() {
    let boot = boot_test::<App>().await.unwrap();
    let ctx = boot.app_context.clone();
    let sandbox = Sandbox::new("restart-open");
    let settings = managed(&sandbox, &ctx);
    let port = sandbox.closed_port();
    let restart = Restart::new(Duration::from_millis(300));
    let serving = tokio::spawn({
        let (restart, ctx, router) = (restart.clone(), ctx.clone(), boot.router.unwrap());
        let params = ServeParams {
            port: port.into(),
            binding: "127.0.0.1".to_string(),
        };
        async move { restart.serve::<App>(router, &ctx, &params).await }
    });

    // A request that never ends, as a page that waits for a run's output never does.
    let mut open = connect(port).await;
    open.write_all(b"GET /settings HTTP/1.1\r\nHost: localhost\r\n")
        .await
        .unwrap();
    assert_eq!(status(port, "/settings").await, "HTTP/1.1 401 Unauthorized");

    restart.ask(&ctx.db, &settings).await.unwrap().unwrap();
    let ended = tokio::time::timeout(LIMIT, serving).await;
    ended
        .expect("the open connection held the restart")
        .unwrap()
        .expect("the pages ended with an error");
    // Nothing listens any more, whatever the connection does.
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
    drop(open);
}

#[tokio::test]
#[serial]
async fn a_connection_that_stays_open_holds_no_stop() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("restart-stop");
    // A stop takes the run lock for good: here that's the sandbox's.
    let ctx = sandbox.context(&boot.app_context, "cat");
    let port = sandbox.closed_port();
    let restart = Restart::new(Duration::from_millis(300));
    // What the system sends the process to stop it: here, the test says when.
    let (stop, told) = tokio::sync::oneshot::channel::<()>();
    let serving = tokio::spawn({
        let (restart, ctx, router) = (restart.clone(), ctx.clone(), boot.router.unwrap());
        let params = ServeParams {
            port: port.into(),
            binding: "127.0.0.1".to_string(),
        };
        let told = async {
            let _ = told.await;
        };
        async move {
            let serving = restart.serve_until::<App>(router, &ctx, &params, told);
            serving.await
        }
    });

    // A request that never ends, as a page that waits for a run's output never does.
    let mut open = connect(port).await;
    open.write_all(b"GET /settings HTTP/1.1\r\nHost: localhost\r\n")
        .await
        .unwrap();
    assert_eq!(status(port, "/settings").await, "HTTP/1.1 401 Unauthorized");
    assert!(!serving.is_finished());

    stop.send(()).unwrap();
    let ended = tokio::time::timeout(LIMIT, serving).await;
    ended
        .expect("the open connection held the stop")
        .unwrap()
        .expect("the pages ended with an error");
    // Nobody asked for a restart: the pages were told to stop.
    assert!(!restart.is_asked());
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
    drop(open);
}

/// What the scheduler runs every minute, in this process.
async fn tick(ctx: &AppContext) {
    let (name, vars) = ("tick".to_string(), loco_rs::task::Vars::default());
    let ticked = loco_rs::boot::run_task::<App>(ctx, Some(&name), &vars);
    ticked.await.unwrap();
}

/// Queue a run of a new task `name` in the sandbox's repo: `cat`, which a tick can start.
async fn waiting(ctx: &AppContext, sandbox: &Sandbox, name: &str) -> i64 {
    let repo = sandbox.repo().to_string_lossy().into_owned();
    queue(&ctx.db, name, &repo, "cat").await.id
}

/// The status of run `id`.
async fn state(ctx: &AppContext, id: i64) -> String {
    let run = m8r::models::runs::Model::find(&ctx.db, id).await;
    run.unwrap().status
}

#[tokio::test]
#[serial]
async fn a_tick_starts_no_run_once_a_restart_is_asked_for() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("restart-tick");
    let ctx = sandbox.context(&boot.app_context, "cat");
    let settings = managed(&sandbox, &boot.app_context);
    // A tick starts the run that waits.
    let first = waiting(&ctx, &sandbox, "review").await;
    tick(&ctx).await;
    assert_eq!(state(&ctx, first).await, "done");

    // Nothing stops a scheduler that ticks in the pages' process when a restart is asked for.
    // The pages have the run lock from then on, so its next tick starts nothing: the run
    // waits for the m8r that comes after.
    let waits = waiting(&ctx, &sandbox, "triage").await;
    let asked = Restart::default().ask(&ctx.db, &settings).await;
    asked.unwrap().unwrap();
    tick(&ctx).await;
    assert_eq!(state(&ctx, waits).await, "queued");
}

#[tokio::test]
#[serial]
async fn a_tick_starts_no_run_once_the_pages_are_told_to_stop() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("restart-stop-tick");
    let ctx = sandbox.context(&boot.app_context, "cat");
    let settings = Settings::from_context(&ctx).unwrap();
    fs::create_dir_all(&settings.data).unwrap();
    let taken = || {
        let lock = File::create(settings.lock_file()).unwrap();
        matches!(lock.try_lock(), Err(TryLockError::WouldBlock))
    };
    let port = sandbox.closed_port();
    // Open connections get a long time, so the pages are still up when the tick comes.
    let restart = Restart::new(LIMIT * 10);
    let (stop, told) = tokio::sync::oneshot::channel::<()>();
    let serving = tokio::spawn({
        let (ctx, router) = (ctx.clone(), boot.router.unwrap());
        let params = ServeParams {
            port: port.into(),
            binding: "127.0.0.1".to_string(),
        };
        let told = async {
            let _ = told.await;
        };
        async move {
            let serving = restart.serve_until::<App>(router, &ctx, &params, told);
            serving.await
        }
    });
    // A page that waits for a run's output, and a run that waits for a tick.
    let mut open = connect(port).await;
    open.write_all(b"GET /settings HTTP/1.1\r\nHost: localhost\r\n")
        .await
        .unwrap();
    assert_eq!(status(port, "/settings").await, "HTTP/1.1 401 Unauthorized");
    // A tick starts the run that waits, and has the run lock for no longer than that.
    let first = waiting(&ctx, &sandbox, "review").await;
    tick(&ctx).await;
    assert_eq!(state(&ctx, first).await, "done");
    let waits = waiting(&ctx, &sandbox, "triage").await;
    assert!(!taken());

    // The pages take the run lock when they're told to stop, before the open connection's
    // time is up.
    stop.send(()).unwrap();
    let held = async {
        while !taken() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let held = tokio::time::timeout(LIMIT, held).await;
    held.expect("the pages didn't take the run lock");
    assert!(!serving.is_finished());
    // A tick that the scheduler started a moment before the stop comes to the lock now. It
    // starts nothing: the end of the pages' process would end the run.
    tick(&ctx).await;
    assert_eq!(state(&ctx, waits).await, "queued");

    // The connection goes, and the pages with it. The lock stays until the process is gone.
    drop(open);
    let ended = tokio::time::timeout(LIMIT, serving).await;
    ended
        .expect("the pages didn't end")
        .unwrap()
        .expect("the pages ended with an error");
    assert!(taken());
}

#[tokio::test]
#[serial]
async fn a_save_of_the_memory_limit_ends_the_pages_as_the_restart_button_does() {
    let boot = boot_test::<App>().await.unwrap();
    let sandbox = Sandbox::new("restart-save-serve");
    // A place where m8r manages its account. No run is in progress.
    let mut ctx = sandbox.context(&boot.app_context, "cat");
    ctx.config.settings.as_mut().unwrap()["managed"] = json!(true);
    let settings = Settings::from_context(&ctx).unwrap();
    let port = sandbox.closed_port();
    let restart = Restart::new(LIMIT * 10);
    let serving = tokio::spawn({
        let (restart, ctx, router) = (restart.clone(), ctx.clone(), boot.router.unwrap());
        let params = ServeParams {
            port: port.into(),
            binding: "127.0.0.1".to_string(),
        };
        async move { restart.serve::<App>(router, &ctx, &params).await }
    });
    assert_eq!(status(port, "/settings").await, "HTTP/1.1 401 Unauthorized");
    // A shell that waits for someone to type, and a run that waits for a tick.
    let terminals = Terminals::of(&ctx).unwrap();
    let terminal = terminals.open(&shell(&sandbox), "kept", "").unwrap();
    assert_eq!(terminal.ended(), None);
    let waits = waiting(&ctx, &sandbox, "review").await;

    // The save changes what a start applies, so it asks for the restart. `tests/account`
    // sends such a save to m8r as a process, by the page and by the API, and sees it end.
    let limit = Changes {
        memory_limit_gb: Some(Some(Limit::Number(8))),
        ..Changes::default()
    };
    let saved = record::Model::change(&ctx.db, None, limit).await;
    let saved = saved.unwrap().unwrap();
    assert_eq!(saved.record.memory_limit_gb, Some(8));
    let pending = restart.after_save(&ctx, &saved).await;
    assert_eq!(pending.unwrap(), Pending::Now);

    // The pages end as they do after the Restart button: no shell is left behind.
    let ended = tokio::time::timeout(LIMIT, serving).await;
    ended
        .expect("the pages didn't end")
        .unwrap()
        .expect("the pages ended with an error");
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
    assert!(terminal.ended().is_some());
    assert!(terminals.list().is_empty());
    // The pages have the run lock until the process is gone, so a tick starts no run that
    // the restart would end.
    let lock = File::create(settings.lock_file()).unwrap();
    assert!(matches!(lock.try_lock(), Err(TryLockError::WouldBlock)));
    tick(&ctx).await;
    assert_eq!(state(&ctx, waits).await, "queued");
}
