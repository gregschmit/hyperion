//! "Restart m8r": the pages' process ends when it's asked to, and never under a run.
//! `tests/account` asks through the page, and sees the process end.

use std::{
    fs::{self, File, TryLockError},
    time::Duration,
};

use loco_rs::{boot::ServeParams, prelude::*};
use m8r::{app::App, restart::Restart, settings::Settings, terminals::Terminals};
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
        "A run is in progress, and a restart would end it. Restart m8r when no run is in \
         progress."
    );
    let review = start(db, queue(db, "review", "/a", "cat").await, "p").await;
    assert_eq!(
        restart.ask(db, &settings).await.unwrap().unwrap_err(),
        format!(
            "Run {} (review) is in progress, and a restart would end it. Restart m8r when no \
             run is in progress.",
            review.id
        )
    );
    let triage = start(db, queue(db, "triage", "/b", "cat").await, "p").await;
    assert_eq!(
        restart.ask(db, &settings).await.unwrap().unwrap_err(),
        format!(
            "Runs {} (review), {} (triage) are in progress, and a restart would end them. \
             Restart m8r when no run is in progress.",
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
